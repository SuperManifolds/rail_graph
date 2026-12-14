//! Fixtures for the meet, platform length, headway, junction, sub-block and
//! grouping rules, and for the sweep on many threads against one.

use super::*;
use crate::constants::BASE_DATE;
use crate::models::{
    BlockBoundary, BlockDirection, Junction, Junctions, Node, Platform, RailwayGraph, Stations,
    Track, TrackDirection, TrackHandedness, Tracks,
};
use crate::train_journey::JourneySegment as Leg;
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use std::collections::HashMap;

const MARGIN: chrono::Duration = chrono::Duration::seconds(30);
const BUFFER: chrono::Duration = chrono::Duration::seconds(30);
const COLOR: &str = "#1F77B4";
const THICKNESS: f64 = 2.0;
const LONG_TRAIN_M: f64 = 250.0;
const SHORT_TRAIN_M: f64 = 150.0;
const TEN_MINUTES_S: i64 = 600;

fn at(h: u32, m: u32, s: u32) -> NaiveDateTime {
    BASE_DATE.and_hms_opt(h, m, s).expect("valid time")
}

fn single() -> Vec<Track> {
    vec![Track {
        direction: TrackDirection::Bidirectional,
    }]
}

fn double() -> Vec<Track> {
    vec![
        Track {
            direction: TrackDirection::Forward,
        },
        Track {
            direction: TrackDirection::Backward,
        },
    ]
}

fn station(
    graph: &mut RailwayGraph,
    name: &str,
    passing_loop: bool,
    lengths: &[Option<f64>],
) -> NodeIndex {
    let node = graph.add_or_get_station(name.to_string());
    let station = graph
        .graph
        .node_weight_mut(node)
        .and_then(Node::as_station_mut)
        .expect("station");
    station.passing_loop = passing_loop;
    station.platforms = lengths
        .iter()
        .enumerate()
        .map(|(i, &length_m)| Platform {
            name: (i + 1).to_string(),
            length_m,
            arrive_from: Vec::new(),
        })
        .collect();
    node
}

fn junction(graph: &mut RailwayGraph, name: &str, grade_separated: bool) -> NodeIndex {
    graph.add_junction(Junction {
        name: Some(name.to_string()),
        position: None,
        routing_rules: Vec::new(),
        label_position: None,
        external_id: None,
        grade_separated,
    })
}

/// A leg over `edge` on `track`, from platform `from` to platform `to`.
fn leg(edge: EdgeIndex, track: usize, from: usize, to: usize) -> Leg {
    Leg {
        edge_index: edge.index(),
        track_index: track,
        origin_platform: from,
        destination_platform: to,
        alternative_platforms: crate::models::AlternativePlatforms::default(),
    }
}

/// `leg` with `origin` and `destination` as the alternatives to its
/// platforms.
fn with_alternatives(leg: &Leg, origin: &[usize], destination: &[usize]) -> Leg {
    Leg {
        alternative_platforms: crate::models::AlternativePlatforms {
            origin: origin.to_vec(),
            destination: destination.to_vec(),
        },
        ..leg.clone()
    }
}

fn journey(
    name: &str,
    line: uuid::Uuid,
    is_forward: bool,
    stops: &[(NodeIndex, NaiveDateTime, NaiveDateTime)],
    legs: Vec<Leg>,
) -> TrainJourney {
    TrainJourney {
        id: uuid::Uuid::new_v4(),
        line_id: line,
        train_number: name.to_string(),
        departure_time: stops[0].2,
        station_times: stops.to_vec(),
        segments: legs,
        color: COLOR.to_string(),
        thickness: THICKNESS,
        route_start_node: stops.first().map(|s| s.0),
        route_end_node: stops.last().map(|s| s.0),
        timing_inherited: vec![false; stops.len()],
        is_forward,
    }
}

fn context(graph: &RailwayGraph) -> SerializableConflictContext {
    let indices = graph
        .graph
        .node_indices()
        .enumerate()
        .map(|(position, node)| (node, position))
        .collect();
    SerializableConflictContext::from_graph(graph, indices, MARGIN, BUFFER, false)
}

fn position(graph: &RailwayGraph, node: NodeIndex) -> usize {
    graph
        .graph
        .node_indices()
        .position(|n| n == node)
        .expect("node in graph")
}

fn of_type(conflicts: &[Conflict], kind: ConflictType) -> Vec<&Conflict> {
    conflicts
        .iter()
        .filter(|c| c.conflict_type == kind)
        .collect()
}

/// Arna - Takvam - Trengereid on single track. Takvam has the given
/// platforms and loop flag.
struct SingleTrack {
    graph: RailwayGraph,
    arna: NodeIndex,
    takvam: NodeIndex,
    trengereid: NodeIndex,
    west: EdgeIndex,
    east: EdgeIndex,
}

fn single_track(takvam_loop: bool, takvam_platforms: &[Option<f64>]) -> SingleTrack {
    let mut graph = RailwayGraph::new();
    let arna = station(&mut graph, "Arna", false, &[None, None]);
    let takvam = station(&mut graph, "Takvam", takvam_loop, takvam_platforms);
    let trengereid = station(&mut graph, "Trengereid", false, &[None, None]);
    let west = graph.add_track(arna, takvam, single(), Some(6.0));
    let east = graph.add_track(takvam, trengereid, single(), Some(5.0));
    SingleTrack {
        graph,
        arna,
        takvam,
        trengereid,
        west,
        east,
    }
}

/// An eastbound train waiting at Takvam 10:00-10:02 and a westbound one
/// there from `west_arrival` to `west_departure` on platform `west_platform`.
fn dwell_meet(
    net: &SingleTrack,
    lines: (uuid::Uuid, uuid::Uuid),
    west_platform: usize,
    west_times: (NaiveDateTime, NaiveDateTime),
) -> Vec<TrainJourney> {
    let east = journey(
        "R40 1001",
        lines.0,
        true,
        &[
            (net.arna, at(9, 50, 0), at(9, 50, 0)),
            (net.takvam, at(10, 0, 0), at(10, 2, 0)),
            (net.trengereid, at(10, 10, 0), at(10, 10, 0)),
        ],
        vec![leg(net.west, 0, 0, 0), leg(net.east, 0, 0, 0)],
    );
    let west = journey(
        "R40 1002",
        lines.1,
        false,
        &[
            (net.trengereid, at(9, 52, 0), at(9, 52, 0)),
            (net.takvam, west_times.0, west_times.1),
            (net.arna, at(10, 12, 0), at(10, 12, 0)),
        ],
        vec![
            leg(net.east, 0, 0, west_platform),
            leg(net.west, 0, west_platform, 0),
        ],
    );
    vec![east, west]
}

#[test]
fn a_meet_at_a_station_without_a_loop_is_invalid() {
    let net = single_track(false, &[Some(400.0)]);
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = dwell_meet(&net, lines, 0, (at(10, 0, 30), at(10, 1, 30)));
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&net.graph));
    let meets = of_type(&conflicts, ConflictType::InvalidMeet);
    assert_eq!(meets.len(), 1, "{conflicts:#?}");
    let meet = meets[0];
    assert_eq!(meet.station1_idx, position(&net.graph, net.takvam));
    assert_eq!(
        meet.platform_idx, None,
        "no passing place names no platform"
    );
    assert_eq!(meet.time, at(10, 0, 30));
    assert_eq!(meet.overlap_s, 60);
    assert_eq!((meet.line1_id, meet.line2_id), lines);
    assert_eq!((meet.forward1, meet.forward2), (true, false));
}

#[test]
fn a_dwell_meet_on_one_loop_track_moves_to_its_alternative() {
    let net = single_track(true, &[None, None]);
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let shared = dwell_meet(&net, lines, 0, (at(10, 0, 30), at(10, 1, 30)));
    let (conflicts, _) = detect_line_conflicts(&shared, &context(&net.graph));
    assert_eq!(of_type(&conflicts, ConflictType::InvalidMeet).len(), 1, "{conflicts:#?}");

    let mut journeys = shared;
    let west = &mut journeys[1].segments;
    west[0] = with_alternatives(&west[0], &[], &[1]);
    west[1] = with_alternatives(&west[1], &[1], &[]);
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&net.graph));
    assert!(of_type(&conflicts, ConflictType::InvalidMeet).is_empty(), "{conflicts:#?}");
    assert!(of_type(&conflicts, ConflictType::PlatformViolation).is_empty(), "{conflicts:#?}");
}

#[test]
fn a_platform_is_violated_only_when_its_alternatives_are_taken_too() {
    // Three trains wait at Arna (two platforms) at once, each on platform
    // 1 with platform 2 as its alternative.
    let mut graph = RailwayGraph::new();
    let bergen = station(&mut graph, "Bergen", false, &[None]);
    let arna = station(&mut graph, "Arna", false, &[None, None]);
    let edge = graph.add_track(bergen, arna, double(), Some(8.0));
    let line = uuid::Uuid::new_v4();
    let run = |number: u32, minute: u32| {
        journey(
            &format!("R40 10{number:02}"),
            line,
            true,
            &[
                (bergen, at(8, minute, 0), at(8, minute, 0)),
                (arna, at(8, minute + 8, 0), at(8, 40, 0)),
            ],
            vec![with_alternatives(&leg(edge, 0, 0, 0), &[], &[1])],
        )
    };
    let journeys = [run(1, 0), run(2, 5), run(3, 10)];
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&graph));
    let violations = of_type(&conflicts, ConflictType::PlatformViolation);
    assert_eq!(violations.len(), 1, "{conflicts:#?}");
    assert_eq!(violations[0].platform_idx, Some(0), "the third train stays on its own");
    assert_eq!(violations[0].journey2_id, "R40 1003");
}

#[test]
fn a_crossing_at_a_loop_meets_on_an_alternative_track() {
    let net = single_track(true, &[None, None]);
    let (east, west) = crossing_at_takvam(&net);
    let (conflicts, _) = detect_line_conflicts(&[east.clone(), west.clone()], &context(&net.graph));
    assert_eq!(of_type(&conflicts, ConflictType::InvalidMeet).len(), 1, "{conflicts:#?}");

    let west = TrainJourney {
        segments: vec![with_alternatives(&west.segments[0], &[1], &[])],
        ..west
    };
    let (conflicts, _) = detect_line_conflicts(&[east, west], &context(&net.graph));
    assert!(of_type(&conflicts, ConflictType::InvalidMeet).is_empty(), "{conflicts:#?}");
    assert!(of_type(&conflicts, ConflictType::PlatformViolation).is_empty(), "{conflicts:#?}");
}

/// The westbound train leaves Takvam ten seconds before the eastbound one
/// arrives there: a station crossing on the Arna - Takvam section.
fn crossing_at_takvam(net: &SingleTrack) -> (TrainJourney, TrainJourney) {
    let line = uuid::Uuid::new_v4();
    let east = journey(
        "R40 1001",
        line,
        true,
        &[
            (net.arna, at(9, 50, 0), at(9, 50, 0)),
            (net.takvam, at(10, 0, 0), at(10, 0, 0)),
        ],
        vec![leg(net.west, 0, 0, 0)],
    );
    let west = journey(
        "R40 1002",
        line,
        false,
        &[
            (net.takvam, at(9, 59, 50), at(9, 59, 50)),
            (net.arna, at(10, 9, 50), at(10, 9, 50)),
        ],
        vec![leg(net.west, 0, 0, 0)],
    );
    (east, west)
}

#[test]
fn a_crossing_on_single_track_at_a_station_without_a_loop_is_invalid() {
    let net = single_track(false, &[None]);
    let (east, west) = crossing_at_takvam(&net);
    let (conflicts, crossings) = detect_line_conflicts(&[east, west], &context(&net.graph));
    assert_eq!(crossings.len(), 1);
    let meets = of_type(&conflicts, ConflictType::InvalidMeet);
    assert_eq!(meets.len(), 1, "{conflicts:#?}");
    assert_eq!(meets[0].station1_idx, position(&net.graph, net.takvam));
    assert_eq!(meets[0].edge_index, None, "a meet is at a node");
}

#[test]
fn a_meet_with_both_trains_on_one_loop_platform_is_invalid() {
    let net = single_track(true, &[Some(400.0), Some(400.0)]);
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = dwell_meet(&net, lines, 0, (at(10, 0, 30), at(10, 1, 30)));
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&net.graph));
    let meets = of_type(&conflicts, ConflictType::InvalidMeet);
    assert_eq!(meets.len(), 1, "{conflicts:#?}");
    assert_eq!(meets[0].platform_idx, Some(0));

    let apart = dwell_meet(&net, lines, 1, (at(10, 0, 30), at(10, 1, 30)));
    let (conflicts, _) = detect_line_conflicts(&apart, &context(&net.graph));
    assert!(
        of_type(&conflicts, ConflictType::InvalidMeet).is_empty(),
        "{conflicts:#?}"
    );
}

#[test]
fn a_meet_on_one_platform_is_reported_once_as_an_invalid_meet() {
    // Both trains wait at Takvam's first loop platform.
    let net = single_track(true, &[Some(400.0), Some(400.0)]);
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = dwell_meet(&net, lines, 0, (at(10, 0, 30), at(10, 1, 30)));
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&net.graph));
    assert_eq!(
        of_type(&conflicts, ConflictType::InvalidMeet).len(),
        1,
        "{conflicts:#?}"
    );
    assert!(
        of_type(&conflicts, ConflictType::PlatformViolation).is_empty(),
        "{conflicts:#?}"
    );

    // A crossing at a one-platform station without a loop.
    let net = single_track(false, &[None]);
    let (east, west) = crossing_at_takvam(&net);
    let (conflicts, _) = detect_line_conflicts(&[east, west], &context(&net.graph));
    assert_eq!(
        of_type(&conflicts, ConflictType::InvalidMeet).len(),
        1,
        "{conflicts:#?}"
    );
    assert!(
        of_type(&conflicts, ConflictType::PlatformViolation).is_empty(),
        "{conflicts:#?}"
    );
}

/// Arna - junction on single track, junction - Trengereid on double track.
/// An eastbound train reaches the junction at 10:00:00 and a westbound one
/// leaves it at 09:59:50 onto the single track.
fn crossing_at_a_track_change(double_side: bool) -> (Vec<Conflict>, Vec<StationCrossing>) {
    let mut graph = RailwayGraph::new();
    let arna = station(&mut graph, "Arna", false, &[None, None]);
    let change = junction(&mut graph, "Takvam track change", false);
    let trengereid = station(&mut graph, "Trengereid", false, &[None, None]);
    let west = graph.add_track(arna, change, single(), Some(6.0));
    let tracks = if double_side { double() } else { single() };
    let east = graph.add_track(change, trengereid, tracks, Some(5.0));
    let east_track = usize::from(double_side);
    let line = uuid::Uuid::new_v4();
    let eastbound = journey(
        "R40 1001",
        line,
        true,
        &[
            (arna, at(9, 50, 0), at(9, 50, 0)),
            (change, at(10, 0, 0), at(10, 0, 0)),
            (trengereid, at(10, 5, 0), at(10, 5, 0)),
        ],
        vec![leg(west, 0, 0, 0), leg(east, 0, 0, 0)],
    );
    let westbound = journey(
        "R40 1002",
        line,
        false,
        &[
            (trengereid, at(9, 54, 50), at(9, 54, 50)),
            (change, at(9, 59, 50), at(9, 59, 50)),
            (arna, at(10, 9, 50), at(10, 9, 50)),
        ],
        vec![leg(east, east_track, 0, 0), leg(west, 0, 0, 0)],
    );
    detect_line_conflicts(&[eastbound, westbound], &context(&graph))
}

#[test]
fn a_junction_where_single_track_becomes_double_is_a_passing_place() {
    let (conflicts, crossings) = crossing_at_a_track_change(true);
    assert_eq!(crossings.len(), 1);
    assert!(
        of_type(&conflicts, ConflictType::InvalidMeet).is_empty(),
        "{conflicts:#?}"
    );

    let (conflicts, crossings) = crossing_at_a_track_change(false);
    assert_eq!(crossings.len(), 1);
    assert_eq!(
        of_type(&conflicts, ConflictType::InvalidMeet).len(),
        1,
        "{conflicts:#?}"
    );
}

/// Arna - junction and junction - Trengereid on single track, junction -
/// Garnes on double track. An eastbound train from Arna to Trengereid
/// reaches the junction at 10:00:00 and a westbound one to Arna leaves it
/// at 09:59:50, coming from Garnes or from Trengereid.
fn meet_at_a_three_way_junction(westbound_from_garnes: bool) -> Vec<Conflict> {
    let mut graph = RailwayGraph::new();
    let arna = station(&mut graph, "Arna", false, &[None, None]);
    let fork = junction(&mut graph, "Takvam junction", false);
    let trengereid = station(&mut graph, "Trengereid", false, &[None, None]);
    let garnes = station(&mut graph, "Garnes", false, &[None, None]);
    let west = graph.add_track(arna, fork, single(), Some(6.0));
    let east = graph.add_track(fork, trengereid, single(), Some(5.0));
    let branch = graph.add_track(fork, garnes, double(), Some(4.0));
    let line = uuid::Uuid::new_v4();
    let eastbound = journey(
        "R40 1001",
        line,
        true,
        &[
            (arna, at(9, 50, 0), at(9, 50, 0)),
            (fork, at(10, 0, 0), at(10, 0, 0)),
            (trengereid, at(10, 5, 0), at(10, 5, 0)),
        ],
        vec![leg(west, 0, 0, 0), leg(east, 0, 0, 0)],
    );
    let (origin, origin_leg) = if westbound_from_garnes {
        (garnes, leg(branch, 1, 0, 0))
    } else {
        (trengereid, leg(east, 0, 0, 0))
    };
    let westbound = journey(
        "R40 1002",
        line,
        false,
        &[
            (origin, at(9, 54, 50), at(9, 54, 50)),
            (fork, at(9, 59, 50), at(9, 59, 50)),
            (arna, at(10, 9, 50), at(10, 9, 50)),
        ],
        vec![origin_leg, leg(west, 0, 0, 0)],
    );
    let (conflicts, crossings) = detect_line_conflicts(&[eastbound, westbound], &context(&graph));
    assert_eq!(crossings.len(), 1, "{crossings:#?}");
    conflicts
}

#[test]
fn a_junction_is_a_passing_place_only_for_a_train_on_its_multi_track_edge() {
    let conflicts = meet_at_a_three_way_junction(false);
    assert_eq!(
        of_type(&conflicts, ConflictType::InvalidMeet).len(),
        1,
        "{conflicts:#?}"
    );

    let conflicts = meet_at_a_three_way_junction(true);
    assert!(
        of_type(&conflicts, ConflictType::InvalidMeet).is_empty(),
        "{conflicts:#?}"
    );
}

#[test]
fn a_meet_on_a_loop_platform_shorter_than_the_train_is_invalid() {
    let net = single_track(true, &[Some(300.0), Some(200.0)]);
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    // The westbound train runs through the loop without stopping.
    let journeys = dwell_meet(&net, lines, 1, (at(10, 1, 0), at(10, 1, 0)));
    let mut ctx = context(&net.graph);
    ctx.train_lengths_m.insert(lines.0, SHORT_TRAIN_M);
    ctx.train_lengths_m.insert(lines.1, LONG_TRAIN_M);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let meets = of_type(&conflicts, ConflictType::InvalidMeet);
    assert_eq!(meets.len(), 1, "{conflicts:#?}");
    assert_eq!(meets[0].platform_idx, Some(1), "the 200 m platform");
    assert!(
        of_type(&conflicts, ConflictType::PlatformTooShort).is_empty(),
        "a train running through does not stop"
    );

    ctx.train_lengths_m.insert(lines.1, SHORT_TRAIN_M);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(
        of_type(&conflicts, ConflictType::InvalidMeet).is_empty(),
        "{conflicts:#?}"
    );
}

#[test]
fn without_platform_length_checks_a_meet_on_a_short_loop_track_is_valid() {
    let net = single_track(true, &[Some(300.0), Some(200.0)]);
    let mut lines = crate::models::Line::create_from_ids(&["R40".to_string(), "R41".to_string()], 0);
    lines[0].train_length_m = Some(SHORT_TRAIN_M);
    lines[1].train_length_m = Some(LONG_TRAIN_M);
    // The westbound 250 m train waits on the 200 m loop track.
    let journeys = dwell_meet(&net, (lines[0].id, lines[1].id), 1, (at(10, 1, 0), at(10, 3, 0)));
    let indices: HashMap<NodeIndex, usize> = net
        .graph
        .graph
        .node_indices()
        .enumerate()
        .map(|(position, node)| (node, position))
        .collect();
    let mut settings = crate::models::ProjectSettings::default();
    let counts = |settings: &crate::models::ProjectSettings| {
        let ctx = SerializableConflictContext::for_project(&net.graph, indices.clone(), settings, &lines);
        let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
        (
            of_type(&conflicts, ConflictType::InvalidMeet).len(),
            of_type(&conflicts, ConflictType::PlatformTooShort).len(),
        )
    };
    assert_eq!(counts(&settings), (1, 1));
    settings.check_platform_length = false;
    assert_eq!(counts(&settings), (0, 0), "the track beside a platform may be longer");
}

/// R40 Bergen - Voss on double track, waiting at Arna (platform 1 is
/// 200 m) and running through Dale (200 m).
fn stop_at_a_short_platform(line: uuid::Uuid) -> (RailwayGraph, NodeIndex, TrainJourney) {
    let mut graph = RailwayGraph::new();
    let bergen = station(&mut graph, "Bergen", false, &[Some(300.0)]);
    let arna = station(&mut graph, "Arna", false, &[Some(200.0), Some(300.0)]);
    let dale = station(&mut graph, "Dale", false, &[Some(200.0)]);
    let voss = station(&mut graph, "Voss", false, &[None]);
    let a = graph.add_track(bergen, arna, double(), Some(8.0));
    let b = graph.add_track(arna, dale, double(), Some(30.0));
    let c = graph.add_track(dale, voss, double(), Some(40.0));
    let run = journey(
        "R40 1001",
        line,
        true,
        &[
            (bergen, at(8, 0, 0), at(8, 0, 0)),
            (arna, at(8, 8, 0), at(8, 9, 0)),
            (dale, at(8, 30, 0), at(8, 30, 0)),
            (voss, at(9, 0, 0), at(9, 0, 0)),
        ],
        vec![leg(a, 0, 0, 0), leg(b, 0, 0, 0), leg(c, 0, 0, 0)],
    );
    (graph, arna, run)
}

#[test]
fn a_stop_at_a_platform_shorter_than_the_train_is_reported() {
    let line = uuid::Uuid::new_v4();
    let (graph, arna, run) = stop_at_a_short_platform(line);
    let mut ctx = context(&graph);
    ctx.train_lengths_m.insert(line, LONG_TRAIN_M);
    let (conflicts, _) = detect_line_conflicts(&[run], &ctx);
    let short = of_type(&conflicts, ConflictType::PlatformTooShort);
    // Arna platform 1 is 200 m. Dale is passed without a stop, Bergen fits
    // and Voss has no known length.
    assert_eq!(short.len(), 1, "{conflicts:#?}");
    assert_eq!(short[0].station1_idx, position(&graph, arna));
    assert_eq!(short[0].platform_idx, Some(0));
    assert_eq!(short[0].time, at(8, 8, 0));
    assert_eq!(short[0].journey1_id, short[0].journey2_id);
}

#[test]
fn platform_lengths_are_checked_only_when_the_project_says_so() {
    let mut line = crate::models::Line::create_from_ids(&["R40".to_string()], 0).remove(0);
    line.train_length_m = Some(LONG_TRAIN_M);
    let (graph, _, run) = stop_at_a_short_platform(line.id);
    let indices: HashMap<NodeIndex, usize> = graph
        .graph
        .node_indices()
        .enumerate()
        .map(|(position, node)| (node, position))
        .collect();
    let mut settings = crate::models::ProjectSettings::default();
    let lines = [line];
    let short_stops = |settings: &crate::models::ProjectSettings| {
        let ctx =
            SerializableConflictContext::for_project(&graph, indices.clone(), settings, &lines);
        let (conflicts, _) = detect_line_conflicts(std::slice::from_ref(&run), &ctx);
        of_type(&conflicts, ConflictType::PlatformTooShort).len()
    };
    assert_eq!(short_stops(&settings), 1);
    settings.check_platform_length = false;
    assert_eq!(short_stops(&settings), 0);
}

/// Bergen - Arna on double track; trains on track 0, `run_s` seconds each.
fn double_track_followers(
    run_s: i64,
    entry_gap_s: i64,
    blocks: &[f64],
) -> (Vec<Conflict>, (uuid::Uuid, uuid::Uuid)) {
    let mut graph = RailwayGraph::new();
    let bergen = station(&mut graph, "Bergen", false, &[None, None]);
    let arna = station(&mut graph, "Arna", false, &[None, None]);
    let edge = graph.add_track(bergen, arna, double(), Some(10.0));
    if let Some(segment) = graph.graph.edge_weight_mut(edge) {
        segment.blocks = blocks
            .iter()
            .map(|&at_km| BlockBoundary {
                at_km,
                track: 0,
                direction: BlockDirection::Forward,
                signal_id: None,
            })
            .collect();
    }
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let start = at(10, 0, 0);
    let run = |name: &str, line, offset: i64| {
        let from = start + chrono::Duration::seconds(offset);
        let to = from + chrono::Duration::seconds(run_s);
        journey(
            name,
            line,
            true,
            &[(bergen, from, from), (arna, to, to)],
            vec![leg(edge, 0, 0, 0)],
        )
    };
    let journeys = [
        run("L1 1001", lines.0, 0),
        run("L2 2001", lines.1, entry_gap_s),
    ];
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&graph));
    (conflicts, lines)
}

#[test]
fn followers_on_one_track_closer_than_the_headway_conflict() {
    let (conflicts, lines) = double_track_followers(TEN_MINUTES_S, 60, &[]);
    let headway = of_type(&conflicts, ConflictType::Headway);
    assert_eq!(headway.len(), 1, "{conflicts:#?}");
    assert_eq!(headway[0].time, at(10, 1, 0));
    assert_eq!(headway[0].overlap_s, 60, "120 s headway, 60 s apart");
    assert!(headway[0].edge_index.is_some());
    let pair = [headway[0].line1_id, headway[0].line2_id];
    assert!(pair.contains(&lines.0) && pair.contains(&lines.1));
    assert!(headway[0].forward1 && headway[0].forward2);

    let (conflicts, _) = double_track_followers(TEN_MINUTES_S, 180, &[]);
    assert!(
        of_type(&conflicts, ConflictType::Headway).is_empty(),
        "{conflicts:#?}"
    );
}

#[test]
fn followers_within_the_headway_conflict_after_the_first_has_left() {
    // A 60 s run with the second train entering 90 s after the first: the
    // first is gone before the second enters, 30 s inside the 120 s headway.
    let (conflicts, _) = double_track_followers(60, 90, &[]);
    let headway = of_type(&conflicts, ConflictType::Headway);
    assert_eq!(headway.len(), 1, "{conflicts:#?}");
    assert_eq!(headway[0].time, at(10, 1, 30));
    assert_eq!(headway[0].overlap_s, 30);

    let (conflicts, _) = double_track_followers(60, 180, &[]);
    assert!(conflicts.is_empty(), "{conflicts:#?}");
}

#[test]
fn followers_apart_on_one_section_and_together_on_the_next_both_conflict() {
    // Bergen - Arna is a 60 s run and Arna - Dale ten minutes, double track
    // throughout; the second train enters each section 90 s after the first.
    let mut graph = RailwayGraph::new();
    let bergen = station(&mut graph, "Bergen", false, &[None, None]);
    let arna = station(&mut graph, "Arna", false, &[None, None]);
    let dale = station(&mut graph, "Dale", false, &[None, None]);
    let short = graph.add_track(bergen, arna, double(), Some(1.0));
    let long = graph.add_track(arna, dale, double(), Some(10.0));
    let run = |name: &str, offset_s: i64| {
        let from = at(10, 0, 0) + chrono::Duration::seconds(offset_s);
        let arna_time = from + chrono::Duration::seconds(60);
        let dale_time = arna_time + chrono::Duration::minutes(10);
        journey(
            name,
            uuid::Uuid::new_v4(),
            true,
            &[
                (bergen, from, from),
                (arna, arna_time, arna_time),
                (dale, dale_time, dale_time),
            ],
            vec![leg(short, 0, 0, 0), leg(long, 0, 0, 0)],
        )
    };
    let (conflicts, _) =
        detect_line_conflicts(&[run("R45 1001", 0), run("R45 1003", 90)], &context(&graph));
    let mut edges: Vec<Option<usize>> = of_type(&conflicts, ConflictType::Headway)
        .iter()
        .map(|c| c.edge_index)
        .collect();
    edges.sort_unstable();
    assert_eq!(
        edges,
        vec![Some(short.index()), Some(long.index())],
        "{conflicts:#?}"
    );
}

#[test]
fn blocks_replace_the_headway_rule_on_their_track() {
    // Ten 1 km blocks of one minute each: 90 s apart never share a block.
    let ten_blocks: Vec<f64> = (1..10).map(f64::from).collect();
    let (conflicts, _) = double_track_followers(TEN_MINUTES_S, 90, &ten_blocks);
    assert!(
        of_type(&conflicts, ConflictType::Headway).is_empty(),
        "{conflicts:#?}"
    );
    // Two 5 km blocks: 90 s apart share the first block for 3.5 minutes.
    let (conflicts, _) = double_track_followers(TEN_MINUTES_S, 90, &[5.0]);
    let headway = of_type(&conflicts, ConflictType::Headway);
    assert_eq!(headway.len(), 1, "{conflicts:#?}");
    assert_eq!(headway[0].overlap_s, 210);
}

/// Arna - Dale on single track, 10 km and 10 minutes, with `blocks`.
fn single_track_followers(second_entry: NaiveDateTime, blocks: &[f64]) -> Vec<Conflict> {
    let mut graph = RailwayGraph::new();
    let arna = station(&mut graph, "Arna", false, &[None, None]);
    let dale = station(&mut graph, "Dale", false, &[None, None]);
    let edge = graph.add_track(arna, dale, single(), Some(10.0));
    if let Some(segment) = graph.graph.edge_weight_mut(edge) {
        segment.blocks = blocks
            .iter()
            .map(|&at_km| BlockBoundary {
                at_km,
                track: 0,
                direction: BlockDirection::Both,
                signal_id: None,
            })
            .collect();
    }
    let line = uuid::Uuid::new_v4();
    let run = |name: &str, from: NaiveDateTime| {
        let to = from + chrono::Duration::minutes(10);
        journey(
            name,
            line,
            true,
            &[(arna, from, from), (dale, to, to)],
            vec![leg(edge, 0, 0, 0)],
        )
    };
    let journeys = [run("R40 1001", at(10, 0, 0)), run("R40 1003", second_entry)];
    detect_line_conflicts(&journeys, &context(&graph)).0
}

#[test]
fn single_track_blocks_are_occupied_one_sub_block_at_a_time() {
    // Without blocks the whole section is one block, held 10:00-10:10.
    let whole = single_track_followers(at(10, 6, 0), &[]);
    assert_eq!(
        of_type(&whole, ConflictType::BlockViolation).len(),
        1,
        "{whole:#?}"
    );
    // A signal at 5 km: the first train leaves the first block at 10:05.
    let split = single_track_followers(at(10, 6, 0), &[5.0]);
    assert!(
        of_type(&split, ConflictType::BlockViolation).is_empty(),
        "{split:#?}"
    );
    let close = single_track_followers(at(10, 4, 0), &[5.0]);
    let violations = of_type(&close, ConflictType::BlockViolation);
    assert_eq!(violations.len(), 1, "{close:#?}");
    assert_eq!(violations[0].time, at(10, 4, 0));
    assert_eq!(violations[0].overlap_s, 60);
}

/// Voss station T, junction J, and branch stations Myrdal (A) and Flåm (B);
/// every section double track.
struct Fork {
    graph: RailwayGraph,
    junction: NodeIndex,
    trunk_station: NodeIndex,
    a: NodeIndex,
    b: NodeIndex,
    trunk: EdgeIndex,
    to_a: EdgeIndex,
    to_b: EdgeIndex,
}

fn fork(grade_separated: bool) -> Fork {
    let mut graph = RailwayGraph::new();
    let trunk_station = station(&mut graph, "Voss", false, &[None, None]);
    let junction = junction(&mut graph, "Myrdal junction", grade_separated);
    let a = station(&mut graph, "Myrdal", false, &[None, None]);
    let b = station(&mut graph, "Flåm", false, &[None, None]);
    let trunk = graph.add_track(trunk_station, junction, double(), Some(5.0));
    let to_a = graph.add_track(junction, a, double(), Some(5.0));
    let to_b = graph.add_track(junction, b, double(), Some(5.0));
    Fork {
        graph,
        junction,
        trunk_station,
        a,
        b,
        trunk,
        to_a,
        to_b,
    }
}

/// Trains from Myrdal and Flåm to Voss, through the junction `gap_s` apart.
fn merging(fork: &Fork, gap_s: i64) -> Vec<TrainJourney> {
    let run = |name: &str, from: NodeIndex, edge: EdgeIndex, offset: i64| {
        let pass = at(10, 5, 0) + chrono::Duration::seconds(offset);
        journey(
            name,
            uuid::Uuid::new_v4(),
            false,
            &[
                (
                    from,
                    pass - chrono::Duration::minutes(5),
                    pass - chrono::Duration::minutes(5),
                ),
                (fork.junction, pass, pass),
                (
                    fork.trunk_station,
                    pass + chrono::Duration::minutes(5),
                    pass + chrono::Duration::minutes(5),
                ),
            ],
            vec![leg(edge, 1, 0, 0), leg(fork.trunk, 1, 0, 0)],
        )
    };
    vec![
        run("R41 101", fork.a, fork.to_a, 0),
        run("FLM 201", fork.b, fork.to_b, gap_s),
    ]
}

#[test]
fn merging_movements_through_a_flat_junction_conflict() {
    let net = fork(false);
    let (conflicts, _) = detect_line_conflicts(&merging(&net, 20), &context(&net.graph));
    let junctions = of_type(&conflicts, ConflictType::Junction);
    assert_eq!(junctions.len(), 1, "{conflicts:#?}");
    assert_eq!(
        junctions[0].station1_idx,
        position(&net.graph, net.junction)
    );
    assert_eq!(junctions[0].edge_index, None);
    assert_eq!(junctions[0].time, at(10, 5, 20));
    assert_eq!(junctions[0].overlap_s, 40, "60 s clearance, 20 s apart");

    let (conflicts, _) = detect_line_conflicts(&merging(&net, 90), &context(&net.graph));
    assert!(
        of_type(&conflicts, ConflictType::Junction).is_empty(),
        "{conflicts:#?}"
    );
}

#[test]
fn a_junction_inside_both_trains_path_blocks_is_left_to_the_path_block_check() {
    // Each line has a path block over its branch and the trunk; with only
    // the first line's, the junction check still judges the merge.
    let net = fork(false);
    let journeys = merging(&net, 20);
    let signalled = |line: uuid::Uuid, branch: EdgeIndex, ctx: &mut SerializableConflictContext| {
        let from = anchor_at(net.junction, branch, 0.0);
        ctx.path_blocks.insert(
            line,
            ResolvedPaths {
                segments: vec![path_segment(1, from, anchor_at(net.junction, net.trunk, 1.0))],
                blocks: vec![path_signal("1", from, &[branch, net.trunk], &[0])],
                stands: Vec::new(),
            },
        );
    };
    let mut ctx = context(&net.graph);
    signalled(journeys[0].line_id, net.to_a, &mut ctx);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert_eq!(of_type(&conflicts, ConflictType::Junction).len(), 1, "{conflicts:#?}");

    signalled(journeys[1].line_id, net.to_b, &mut ctx);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(of_type(&conflicts, ConflictType::Junction).is_empty(), "{conflicts:#?}");
}

#[test]
fn opposing_movements_through_a_flat_junction_conflict_and_diverging_ones_do_not() {
    let net = fork(false);
    let pass = at(10, 5, 0);
    let minutes = chrono::Duration::minutes;
    // Voss to Myrdal on track 0, and Flåm to Voss on track 1, 30 s apart.
    let up = journey(
        "R41 102",
        uuid::Uuid::new_v4(),
        true,
        &[
            (net.trunk_station, pass - minutes(5), pass - minutes(5)),
            (net.junction, pass, pass),
            (net.a, pass + minutes(5), pass + minutes(5)),
        ],
        vec![leg(net.trunk, 0, 0, 0), leg(net.to_a, 0, 0, 0)],
    );
    let down_pass = pass + chrono::Duration::seconds(30);
    let down = journey(
        "FLM 201",
        uuid::Uuid::new_v4(),
        false,
        &[
            (net.b, down_pass - minutes(5), down_pass - minutes(5)),
            (net.junction, down_pass, down_pass),
            (
                net.trunk_station,
                down_pass + minutes(5),
                down_pass + minutes(5),
            ),
        ],
        vec![leg(net.to_b, 1, 0, 0), leg(net.trunk, 1, 0, 0)],
    );
    let (conflicts, _) = detect_line_conflicts(&[up.clone(), down], &context(&net.graph));
    assert_eq!(
        of_type(&conflicts, ConflictType::Junction).len(),
        1,
        "{conflicts:#?}"
    );

    // Voss to Myrdal and Voss to Flåm: they part at the junction.
    let other = journey(
        "FLM 202",
        uuid::Uuid::new_v4(),
        true,
        &[
            (
                net.trunk_station,
                down_pass - minutes(5),
                down_pass - minutes(5),
            ),
            (net.junction, down_pass, down_pass),
            (net.b, down_pass + minutes(5), down_pass + minutes(5)),
        ],
        vec![leg(net.trunk, 0, 0, 0), leg(net.to_b, 0, 0, 0)],
    );
    let (conflicts, _) = detect_line_conflicts(&[up, other], &context(&net.graph));
    assert!(
        of_type(&conflicts, ConflictType::Junction).is_empty(),
        "{conflicts:#?}"
    );
}

/// A train from `nodes[0]` through the junction `nodes[1]` to `nodes[2]`,
/// over `legs` as (edge, track), passing the junction at `pass`.
fn through_junction(
    name: &str,
    nodes: [NodeIndex; 3],
    legs: [(EdgeIndex, usize); 2],
    pass: NaiveDateTime,
) -> TrainJourney {
    let five = chrono::Duration::minutes(5);
    journey(
        name,
        uuid::Uuid::new_v4(),
        true,
        &[
            (nodes[0], pass - five, pass - five),
            (nodes[1], pass, pass),
            (nodes[2], pass + five, pass + five),
        ],
        vec![
            leg(legs[0].0, legs[0].1, 0, 0),
            leg(legs[1].0, legs[1].1, 0, 0),
        ],
    )
}

/// Junction conflicts on the fork laid out with Voss to the west, Myrdal
/// to the north-east and Flåm to the south-east, for an outward train from
/// Voss to `outward_to` and an inward one 30 s later from the other branch.
fn opposing_on_a_laid_out_fork(outward_to_myrdal: bool, handedness: TrackHandedness) -> usize {
    opposing_on_a_fork(fork(false), outward_to_myrdal, handedness)
}

/// [`opposing_on_a_laid_out_fork`] on `net`.
fn opposing_on_a_fork(
    mut net: Fork,
    outward_to_myrdal: bool,
    handedness: TrackHandedness,
) -> usize {
    for (node, position) in [
        (net.trunk_station, (0.0, 0.0)),
        (net.junction, (100.0, 0.0)),
        (net.a, (200.0, -50.0)),
        (net.b, (200.0, 50.0)),
    ] {
        net.graph.set_station_position(node, position);
    }
    let ((to, to_edge), (from, from_edge)) = if outward_to_myrdal {
        ((net.a, net.to_a), (net.b, net.to_b))
    } else {
        ((net.b, net.to_b), (net.a, net.to_a))
    };
    let pass = at(10, 5, 0);
    let outward = through_junction(
        "R41 102",
        [net.trunk_station, net.junction, to],
        [(net.trunk, 0), (to_edge, 0)],
        pass,
    );
    let inward = through_junction(
        "FLM 201",
        [from, net.junction, net.trunk_station],
        [(from_edge, 1), (net.trunk, 1)],
        pass + chrono::Duration::seconds(30),
    );
    let ctx = context(&net.graph).with_handedness(handedness);
    let (conflicts, _) = detect_line_conflicts(&[outward, inward], &ctx);
    of_type(&conflicts, ConflictType::Junction).len()
}

#[test]
fn opposing_movements_conflict_only_where_their_paths_cross_for_the_handedness() {
    // Right-hand running: the train to the left branch crosses the inward
    // track, the one to the right branch does not.
    assert_eq!(
        opposing_on_a_laid_out_fork(true, TrackHandedness::RightHand),
        1
    );
    assert_eq!(
        opposing_on_a_laid_out_fork(false, TrackHandedness::RightHand),
        0
    );
    // Left-hand running mirrors it.
    assert_eq!(
        opposing_on_a_laid_out_fork(true, TrackHandedness::LeftHand),
        0
    );
    assert_eq!(
        opposing_on_a_laid_out_fork(false, TrackHandedness::LeftHand),
        1
    );
}

/// The fork with tracks that curve: the line to Myrdal leaves the junction
/// heading south-east before turning north, the one to Flåm north-east
/// before turning south. `bearing_to_flam` is `None` when the import knew
/// no geometry for that branch.
fn curved_fork(bearing_to_flam: Option<f64>) -> Fork {
    let mut net = fork(false);
    let bearings = [
        (net.trunk, None, Some(270.0)),
        (net.to_a, Some(120.0), None),
        (net.to_b, bearing_to_flam, None),
    ];
    for (edge, source, target) in bearings {
        let segment = net.graph.graph.edge_weight_mut(edge).expect("edge");
        segment.source_bearing_deg = source;
        segment.target_bearing_deg = target;
    }
    net
}

#[test]
fn junction_sides_follow_the_track_direction_on_curved_branches() {
    let right = TrackHandedness::RightHand;
    // Seen from Voss, Myrdal lies to the left but its track leaves to the
    // right, so an outward train to Myrdal stays clear of the inward track.
    assert_eq!(opposing_on_a_fork(curved_fork(Some(60.0)), true, right), 0);
    assert_eq!(opposing_on_a_fork(curved_fork(Some(60.0)), false, right), 1);
    // Without a bearing on every branch the straight lines decide.
    assert_eq!(opposing_on_a_fork(curved_fork(None), true, right), 1);
    assert_eq!(opposing_on_a_fork(curved_fork(None), false, right), 0);
}

/// Voss -> Myrdal with a junction 5 km out to Flåm, read from a sidecar,
/// with the track bearings at the junction when `bearings` holds them, and
/// double track on both branches.
fn sidecar_fork(bearings: &str) -> Fork {
    use crate::import::nimby_sidecar::{apply_sections, parse_sidecar, SidecarReport};
    let mut project = crate::models::Project::empty();
    let graph = &mut project.graph;
    let mut nimby_station = |name: &str, id: &str| {
        let node = station(graph, name, false, &[None, None]);
        if let Some(station) = graph.graph[node].as_station_mut() {
            station.external_id = Some(id.to_string());
        }
        node
    };
    let trunk_station = nimby_station("Voss", "0x4");
    let a = nimby_station("Myrdal", "0x5");
    let b = nimby_station("Flåm", "0x6");
    graph.add_track(trunk_station, a, double(), Some(10.0));
    graph.add_track(trunk_station, b, double(), Some(10.0));
    let double_track = r#"[{"direction": "forward"}, {"direction": "backward"}]"#;
    let sidecar = format!(
        r#"{{"schema": "nimby-railgraph-sidecar", "version": 1, "sections": [
            {{"from": "0x4", "to": "0x5", "length_km": 10.0, "tracks": {double_track},
              "junctions": [{{"km": 5.0, "to_station": "0x6"{bearings}}}]}},
            {{"from": "0x4", "to": "0x6", "length_km": 10.0, "tracks": {double_track}}}
        ]}}"#
    );
    let mut report = SidecarReport::default();
    apply_sections(
        &mut project,
        &parse_sidecar(&sidecar).expect("sidecar"),
        &mut report,
    );
    assert!(report.warnings.is_empty(), "{:?}", report.warnings);
    let graph = project.graph;
    let junction = graph
        .graph
        .node_indices()
        .find(|&node| graph.is_junction(node))
        .expect("junction");
    let edge = |to: NodeIndex| graph.graph.find_edge(junction, to).expect("branch");
    let (trunk, to_a, to_b) = (
        graph.graph.find_edge(trunk_station, junction).expect("trunk"),
        edge(a),
        edge(b),
    );
    Fork {
        graph,
        junction,
        trunk_station,
        a,
        b,
        trunk,
        to_a,
        to_b,
    }
}

#[test]
fn a_sidecar_with_bearings_gives_the_junction_sides_of_the_track() {
    let right = TrackHandedness::RightHand;
    // The sidecar reads the line to Myrdal leaving the junction south-east
    // and the one to Flåm north-east, against the straight lines.
    let bearings = r#", "along_bearing_deg": 120.0, "branch_bearing_deg": 60.0"#;
    assert_eq!(opposing_on_a_fork(sidecar_fork(bearings), true, right), 0);
    assert_eq!(opposing_on_a_fork(sidecar_fork(bearings), false, right), 1);
    assert_eq!(opposing_on_a_fork(sidecar_fork(""), true, right), 1);
    assert_eq!(opposing_on_a_fork(sidecar_fork(""), false, right), 0);
}

#[test]
fn grade_separated_junctions_are_skipped() {
    let net = fork(true);
    let (conflicts, _) = detect_line_conflicts(&merging(&net, 20), &context(&net.graph));
    assert!(
        of_type(&conflicts, ConflictType::Junction).is_empty(),
        "{conflicts:#?}"
    );
}

#[test]
fn detection_stops_at_the_cap_given() {
    let net = fork(false);
    let journeys: Vec<TrainJourney> = (0..6).flat_map(|i| merging(&net, 5 * i)).collect();
    let (all, _) = detect_line_conflicts(&journeys, &context(&net.graph));
    assert!(all.len() > 3);
    let (capped, _) = detect_line_conflicts(&journeys, &context(&net.graph).with_max_conflicts(3));
    assert_eq!(capped.len(), 3);
}

#[test]
fn a_sink_receives_every_conflict_whatever_the_cap() {
    let net = fork(false);
    let journeys: Vec<TrainJourney> = (0..6).flat_map(|i| merging(&net, 5 * i)).collect();
    let (all, _) = detect_line_conflicts(&journeys, &context(&net.graph));
    assert!(all.len() > 3);
    let mut received = Vec::new();
    detect_line_conflicts_into(
        &journeys,
        &context(&net.graph).with_max_conflicts(3),
        |conflict| received.push(conflict),
    );
    assert_eq!(received, all);
}

fn grouped_conflict(
    time: NaiveDateTime,
    edge: Option<usize>,
    trains: ((uuid::Uuid, bool), (uuid::Uuid, bool)),
    overlap_s: i64,
) -> Conflict {
    let ((line1, forward1), (line2, forward2)) = trains;
    Conflict {
        time,
        position: 0.5,
        station1_idx: 3,
        station2_idx: 4,
        journey1_id: format!("R40 {}", time.format("%H%M")),
        journey2_id: format!("R45 {}", time.format("%H%M")),
        conflict_type: ConflictType::HeadOn,
        segment1_times: None,
        segment2_times: None,
        platform_idx: None,
        edge_index: edge,
        timing_uncertain: false,
        actual1_times: None,
        actual2_times: None,
        line1_id: line1,
        line2_id: line2,
        forward1,
        forward2,
        overlap_s,
    }
}

#[test]
fn conflicts_group_by_type_place_lines_and_directions() {
    let r40 = (uuid::Uuid::new_v4(), true);
    let r45 = (uuid::Uuid::new_v4(), false);
    let mut conflicts: Vec<Conflict> = (0..4)
        .map(|i| grouped_conflict(at(7 + i, 10, 0), Some(12), (r40, r45), 30 + i64::from(i)))
        .collect();
    // The same pair named the other way round joins the group.
    conflicts.push(grouped_conflict(at(11, 10, 0), Some(12), (r45, r40), 20));
    // Another section, and the same section with the directions swapped.
    conflicts.push(grouped_conflict(at(6, 0, 0), Some(13), (r40, r45), 5));
    conflicts.push(grouped_conflict(
        at(8, 0, 0),
        Some(12),
        ((r40.0, false), (r45.0, true)),
        5,
    ));
    // An irregular pattern on a third section.
    for (h, m) in [(9, 0), (9, 7), (10, 40), (14, 3)] {
        conflicts.push(grouped_conflict(at(h, m, 0), Some(14), (r40, r45), 10));
    }

    let mut grouping = ConflictGroups::default();
    for conflict in &conflicts {
        grouping.add(conflict);
    }
    let groups = grouping.into_groups();
    assert_eq!(groups.len(), 4);
    let hourly = groups
        .iter()
        .find(|g| g.first.edge_index == Some(12) && g.first.forward1)
        .expect("hourly group");
    assert_eq!(hourly.count, 5);
    assert_eq!(hourly.first_time, at(7, 10, 0));
    assert_eq!(hourly.period_s, Some(3600));
    assert_eq!(hourly.max_overlap_s, 33);
    assert_eq!(
        (hourly.first.line1_id, hourly.first.line2_id),
        (r40.0, r45.0)
    );
    assert_eq!(
        (hourly.first.forward1, hourly.first.forward2),
        (true, false)
    );

    let single = groups
        .iter()
        .find(|g| g.first.edge_index == Some(13))
        .expect("single");
    assert_eq!((single.count, single.period_s), (1, None));
    let irregular = groups
        .iter()
        .find(|g| g.first.edge_index == Some(14))
        .expect("irregular");
    assert_eq!((irregular.count, irregular.period_s), (4, None));
    // Groups are ordered by their first conflict.
    assert_eq!(groups[0].first_time, at(6, 0, 0));
    assert!(groups
        .windows(2)
        .all(|w| w[0].first_time <= w[1].first_time));
}

/// One stopping pattern run every `interval_s` from 05:00 to 23:00: stops
/// as (node, arrival, departure) in minutes after the start, and its legs.
struct Pattern {
    name: &'static str,
    line: uuid::Uuid,
    forward: bool,
    stops: Vec<(NodeIndex, i64, i64)>,
    legs: Vec<Leg>,
    first_offset_s: i64,
    interval_s: i64,
}

const PATTERN_FIRST: (u32, u32) = (5, 0);
const PATTERN_DAY_S: i64 = 18 * 3600;
/// Start of the first L1 and L1R runs, after 05:00.
const L1_FIRST_S: i64 = 300;
/// Start of the first R2 run: half a minute before an L1R train ends its
/// ten-minute run at Bergen.
const R2_FIRST_S: i64 = L1_FIRST_S + 570;
/// Start of the first R2R run: four minutes after R2, so both stand at
/// Trengereid together.
const R2R_FIRST_S: i64 = R2_FIRST_S + 240;

impl Pattern {
    fn journeys(&self) -> Vec<TrainJourney> {
        let first = at(PATTERN_FIRST.0, PATTERN_FIRST.1, 0);
        (0..=(PATTERN_DAY_S - self.first_offset_s) / self.interval_s)
            .map(|run| {
                let start = first + chrono::Duration::seconds(self.first_offset_s + run * self.interval_s);
                let time = |minutes: i64| start + chrono::Duration::minutes(minutes);
                let stops: Vec<_> = self
                    .stops
                    .iter()
                    .map(|&(node, arrival, departure)| (node, time(arrival), time(departure)))
                    .collect();
                let name = format!("{} {run}", self.name);
                journey(&name, self.line, self.forward, &stops, self.legs.clone())
            })
            .collect()
    }
}

/// Bergen - flat junction on double track with blocks, a double-track
/// branch with a block to Arna, and a single-track branch over the loops of
/// Takvam and Stanghelle and the one-platform halt Trengereid to Dale. Lines
/// run both ways on both branches all day, so the run meets trains on
/// single track, follows them through blocks and within the headway,
/// crosses them at the junction and stops trains at short platforms.
fn rule_network(interval_s: i64) -> (Vec<TrainJourney>, SerializableConflictContext) {
    let mut graph = RailwayGraph::new();
    let bergen = station(&mut graph, "Bergen", false, &[Some(220.0), Some(220.0)]);
    let fork = junction(&mut graph, "Arna junction", false);
    let arna = station(&mut graph, "Arna", false, &[Some(250.0), Some(150.0)]);
    let takvam = station(&mut graph, "Takvam", true, &[Some(400.0), Some(400.0)]);
    let halt = station(&mut graph, "Trengereid", false, &[Some(120.0)]);
    let stanghelle = station(&mut graph, "Stanghelle", true, &[Some(400.0), Some(400.0)]);
    let dale = station(&mut graph, "Dale", false, &[Some(250.0), Some(250.0)]);
    let trunk = graph.add_track(bergen, fork, double(), Some(6.0));
    let to_arna = graph.add_track(fork, arna, double(), Some(8.0));
    let to_takvam = graph.add_track(fork, takvam, single(), Some(5.0));
    let to_halt = graph.add_track(takvam, halt, single(), Some(5.0));
    let to_stanghelle = graph.add_track(halt, stanghelle, single(), Some(5.0));
    let to_dale = graph.add_track(stanghelle, dale, single(), Some(5.0));
    for (edge, at_km) in [(trunk, 3.0), (to_arna, 4.0)] {
        if let Some(segment) = graph.graph.edge_weight_mut(edge) {
            segment.blocks = [(0, BlockDirection::Forward), (1, BlockDirection::Backward)]
                .map(|(track, direction)| BlockBoundary { at_km, track, direction, signal_id: None })
                .to_vec();
        }
    }
    let (arna_line, dale_line) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let patterns = [
        Pattern {
            name: "L1",
            line: arna_line,
            forward: true,
            stops: vec![(bergen, 0, 0), (fork, 4, 4), (arna, 10, 10)],
            legs: vec![leg(trunk, 0, 0, 0), leg(to_arna, 0, 0, 1)],
            first_offset_s: L1_FIRST_S,
            interval_s,
        },
        Pattern {
            name: "L1R",
            line: arna_line,
            forward: false,
            stops: vec![(arna, 0, 0), (fork, 6, 6), (bergen, 10, 10)],
            legs: vec![leg(to_arna, 1, 0, 0), leg(trunk, 1, 0, 1)],
            first_offset_s: L1_FIRST_S,
            interval_s,
        },
        Pattern {
            name: "R2",
            line: dale_line,
            forward: true,
            stops: vec![(bergen, 0, 0), (fork, 4, 4), (takvam, 9, 10), (halt, 15, 16), (stanghelle, 21, 22), (dale, 27, 27)],
            legs: vec![
                leg(trunk, 0, 1, 0),
                leg(to_takvam, 0, 0, 0),
                leg(to_halt, 0, 0, 0),
                leg(to_stanghelle, 0, 0, 0),
                leg(to_dale, 0, 0, 0),
            ],
            // Leaves Bergen's second platform as an L1R train arrives there.
            first_offset_s: R2_FIRST_S,
            interval_s: 2 * interval_s,
        },
        Pattern {
            name: "R2R",
            line: dale_line,
            forward: false,
            stops: vec![(dale, 0, 0), (stanghelle, 5, 6), (halt, 11, 12), (takvam, 17, 18), (fork, 23, 23), (bergen, 27, 27)],
            legs: vec![
                leg(to_dale, 0, 1, 1),
                leg(to_stanghelle, 0, 1, 0),
                leg(to_halt, 0, 0, 1),
                leg(to_takvam, 0, 1, 0),
                leg(trunk, 1, 0, 1),
            ],
            // Stands at Trengereid with an R2 train.
            first_offset_s: R2R_FIRST_S,
            interval_s: 2 * interval_s,
        },
    ];
    let journeys = patterns.iter().flat_map(Pattern::journeys).collect();
    let mut ctx = context(&graph);
    ctx.train_lengths_m.insert(arna_line, LONG_TRAIN_M);
    ctx.train_lengths_m.insert(dale_line, SHORT_TRAIN_M);
    (journeys, ctx)
}

/// What `detect_line_conflicts` finds with the sweep on `threads` threads.
fn detect_on_threads(
    threads: usize,
    journeys: &[TrainJourney],
    serializable_ctx: &SerializableConflictContext,
) -> (Vec<Conflict>, Vec<StationCrossing>) {
    let ctx = ConflictContext::new(serializable_ctx, serializable_ctx.max_conflicts);
    let cache = SweepCache::new(journeys, &ctx);
    let mut results = ConflictResults::default();
    sweep_on_threads(threads, &cache, journeys, &ctx, &mut results, &mut |_| {});
    (results.conflicts, results.station_crossings)
}

/// What a sink of `detect_line_conflicts_into` receives with the sweep on
/// `threads` threads.
fn sink_on_threads(
    threads: usize,
    journeys: &[TrainJourney],
    serializable_ctx: &SerializableConflictContext,
) -> Vec<Conflict> {
    let ctx = ConflictContext::new(serializable_ctx, usize::MAX);
    let cache = SweepCache::new(journeys, &ctx);
    let mut results = ConflictResults::default();
    let mut received = Vec::new();
    let mut flush = |results: &mut ConflictResults| {
        received.append(&mut results.conflicts);
        results.station_crossings.clear();
    };
    sweep_on_threads(threads, &cache, journeys, &ctx, &mut results, &mut flush);
    flush(&mut results);
    received
}

const SWEEP_THREADS: usize = 4;
const RULE_INTERVAL_S: i64 = 600;
/// Lines every three minutes: over `MIN_PARALLEL_JOURNEYS` journeys, so
/// the public functions split the sweep on a machine with several cores.
const CROWDED_INTERVAL_S: i64 = 180;

#[test]
fn the_sweep_on_many_threads_finds_what_one_thread_finds() {
    let (crowded, _) = rule_network(CROWDED_INTERVAL_S);
    assert!(crowded.len() >= parallel::MIN_PARALLEL_JOURNEYS);
    for interval_s in [RULE_INTERVAL_S, CROWDED_INTERVAL_S] {
        let (journeys, ctx) = rule_network(interval_s);
        let ctx = ctx.with_max_conflicts(usize::MAX);
        let one = detect_on_threads(1, &journeys, &ctx);
        for kind in [
            ConflictType::BlockViolation,
            ConflictType::InvalidMeet,
            ConflictType::PlatformViolation,
            ConflictType::PlatformTooShort,
            ConflictType::Headway,
            ConflictType::Junction,
        ] {
            assert!(!of_type(&one.0, kind).is_empty(), "the fixture has a {kind:?}");
        }
        assert_eq!(detect_on_threads(SWEEP_THREADS, &journeys, &ctx), one);
        assert_eq!(sink_on_threads(SWEEP_THREADS, &journeys, &ctx), one.0);
        assert_eq!(sink_on_threads(1, &journeys, &ctx), one.0);
        assert_eq!(detect_line_conflicts(&journeys, &ctx), one);
        let mut received = Vec::new();
        detect_line_conflicts_into(&journeys, &ctx, |conflict| received.push(conflict));
        assert_eq!(received, one.0);
    }
}

#[test]
fn the_sweep_on_many_threads_stops_where_one_thread_stops_at_every_cap() {
    let (journeys, ctx) = rule_network(RULE_INTERVAL_S);
    let total = detect_on_threads(1, &journeys, &ctx.clone().with_max_conflicts(usize::MAX)).0.len();
    for cap in 1..=total + 1 {
        let capped = ctx.clone().with_max_conflicts(cap);
        assert_eq!(
            detect_on_threads(SWEEP_THREADS, &journeys, &capped),
            detect_on_threads(1, &journeys, &capped),
            "cap {cap}"
        );
    }
}

/// An eastbound train stands at Takvam (no loop, one platform) 10:00-10:04
/// and at Trengereid from 10:10 while a shuttle from Trengereid calls at
/// Takvam twice during the first stand and then stands at Trengereid; all
/// `hours_earlier` than that.
fn shuttle_meeting_twice(net: &SingleTrack, hours_earlier: i64) -> Vec<TrainJourney> {
    let at = |h: u32, m: u32, s: u32| at(h, m, s) - chrono::Duration::hours(hours_earlier);
    let east = journey(
        "R40 1001",
        uuid::Uuid::new_v4(),
        true,
        &[
            (net.arna, at(9, 54, 0), at(9, 54, 0)),
            (net.takvam, at(10, 0, 0), at(10, 4, 0)),
            (net.trengereid, at(10, 10, 0), at(10, 20, 0)),
        ],
        vec![leg(net.west, 0, 0, 0), leg(net.east, 0, 0, 0)],
    );
    let shuttle = journey(
        "R40 1902",
        uuid::Uuid::new_v4(),
        false,
        &[
            (net.trengereid, at(9, 59, 0), at(9, 59, 0)),
            (net.takvam, at(10, 0, 0), at(10, 0, 20)),
            (net.trengereid, at(10, 1, 0), at(10, 1, 20)),
            (net.takvam, at(10, 2, 0), at(10, 2, 20)),
            (net.trengereid, at(10, 3, 0), at(10, 15, 0)),
        ],
        vec![leg(net.east, 0, 0, 0); 4],
    );
    vec![east, shuttle]
}

#[test]
fn a_piece_whose_meets_drop_more_than_they_add_stops_where_one_thread_stops() {
    // Both shuttle calls are invalid meets, and each drops both platform
    // violations at Takvam: the pair holds five conflicts before the drop
    // and three after it. The earlier run puts conflicts before the later
    // one's piece of the sweep.
    let net = single_track(false, &[None]);
    let journeys = [shuttle_meeting_twice(&net, 3), shuttle_meeting_twice(&net, 0)].concat();
    let ctx = context(&net.graph);
    let (all, _) = detect_on_threads(1, &journeys, &ctx);
    assert_eq!(of_type(&all, ConflictType::InvalidMeet).len(), 4, "{all:#?}");
    assert_eq!(of_type(&all, ConflictType::PlatformViolation).len(), 2, "{all:#?}");
    for cap in 1..=all.len() + 2 {
        let capped = ctx.clone().with_max_conflicts(cap);
        assert_eq!(
            detect_on_threads(SWEEP_THREADS, &journeys, &capped),
            detect_on_threads(1, &journeys, &capped),
            "cap {cap}"
        );
    }
}

/// Where a train is on `edge`, entered from `from`, as a fraction of it.
fn anchor_at(from: NodeIndex, edge: EdgeIndex, fraction: f64) -> PathAnchor {
    PathAnchor {
        from_node: from.index(),
        edge: edge.index(),
        fraction,
    }
}

/// Track segment `id` from `enter` to `exit` on a forward route.
fn path_segment(id: usize, enter: PathAnchor, exit: PathAnchor) -> ResolvedPathSegment {
    ResolvedPathSegment {
        id,
        forward: true,
        enter,
        exit,
        alt: false,
    }
}

/// Path signal `signal` at `enter` on a forward route, over `edges`,
/// reserving the line's path segments at `segments`.
fn path_signal(
    signal: &str,
    enter: PathAnchor,
    edges: &[EdgeIndex],
    segments: &[usize],
) -> ResolvedPathBlock {
    ResolvedPathBlock {
        signal: signal.to_string(),
        forward: true,
        enter,
        edges: edges.iter().map(|edge| edge.index()).collect(),
        segments: segments.to_vec(),
    }
}

/// The path-blocked conflicts where `journey` waits.
fn waits_of<'a>(conflicts: &'a [Conflict], journey: &str) -> Vec<&'a Conflict> {
    of_type(conflicts, ConflictType::PathBlocked)
        .into_iter()
        .filter(|c| c.journey1_id == journey)
        .collect()
}

/// Lillestrøm - Bryn - Oslo S on double track, 13 km and 4 km, westbound on
/// track 0, Bryn with two platforms.
struct Romeriksporten {
    graph: RailwayGraph,
    lillestrom: NodeIndex,
    bryn: NodeIndex,
    oslo: NodeIndex,
    tunnel: EdgeIndex,
    city: EdgeIndex,
}

const TUNNEL_KM: f64 = 13.0;
const CITY_KM: f64 = 4.0;
const PATH_TRAIN_M: f64 = 200.0;

fn romeriksporten() -> Romeriksporten {
    let mut graph = RailwayGraph::new();
    let lillestrom = station(&mut graph, "Lillestrøm", false, &[None, None]);
    let bryn = station(&mut graph, "Bryn", false, &[None, None]);
    let oslo = station(&mut graph, "Oslo S", false, &[None, None]);
    let tunnel = graph.add_track(lillestrom, bryn, double(), Some(TUNNEL_KM));
    let city = graph.add_track(bryn, oslo, double(), Some(CITY_KM));
    Romeriksporten {
        graph,
        lillestrom,
        bryn,
        oslo,
        tunnel,
        city,
    }
}

impl Romeriksporten {
    /// A westbound train leaving Lillestrøm at `leave`, ten minutes to
    /// Bryn, standing there `dwell_s`, four minutes on to Oslo S.
    fn west(&self, name: &str, line: uuid::Uuid, leave: NaiveDateTime, dwell_s: i64) -> TrainJourney {
        let bryn = leave + chrono::Duration::minutes(10);
        let bryn_leave = bryn + chrono::Duration::seconds(dwell_s);
        let oslo = bryn_leave + chrono::Duration::minutes(4);
        journey(
            name,
            line,
            true,
            &[
                (self.lillestrom, leave, leave),
                (self.bryn, bryn, bryn_leave),
                (self.oslo, oslo, oslo),
            ],
            vec![leg(self.tunnel, 0, 0, 0), leg(self.city, 0, 0, 0)],
        )
    }

    /// The westbound track segments: the tunnel (id 1), Bryn platform 1
    /// (id 2), the track to signal 3752.2 (id 3) and on to Oslo S (id 4).
    /// With `signals`, signal 8553.1 in the tunnel reserves ids 1 to 3 and
    /// 3752.2 reserves id 4.
    fn paths(&self, signals: bool) -> ResolvedPaths {
        let segments = vec![
            path_segment(
                1,
                anchor_at(self.lillestrom, self.tunnel, 0.05),
                anchor_at(self.lillestrom, self.tunnel, 0.98),
            ),
            path_segment(
                2,
                anchor_at(self.lillestrom, self.tunnel, 0.98),
                anchor_at(self.bryn, self.city, 0.0),
            ),
            path_segment(
                3,
                anchor_at(self.bryn, self.city, 0.0),
                anchor_at(self.bryn, self.city, 0.1),
            ),
            path_segment(
                4,
                anchor_at(self.bryn, self.city, 0.1),
                anchor_at(self.bryn, self.city, 1.0),
            ),
        ];
        let blocks = if signals {
            vec![
                path_signal(
                    "8553.1",
                    anchor_at(self.lillestrom, self.tunnel, 0.1),
                    &[self.tunnel, self.city],
                    &[0, 1, 2],
                ),
                path_signal("3752.2", anchor_at(self.bryn, self.city, 0.1), &[self.city], &[3]),
            ]
        } else {
            Vec::new()
        };
        ResolvedPaths { segments, blocks, stands: Vec::new() }
    }

    /// The context with the westbound segments on `lines`, their signals
    /// on those of `signalled`, and trains of `PATH_TRAIN_M` on each.
    fn context(&self, lines: &[uuid::Uuid], signalled: &[uuid::Uuid]) -> SerializableConflictContext {
        let mut ctx = context(&self.graph);
        for &line in lines {
            ctx.path_blocks.insert(line, self.paths(signalled.contains(&line)));
            ctx.train_lengths_m.insert(line, PATH_TRAIN_M);
        }
        ctx
    }
}

/// R15 leaves Lillestrøm 12:30 and stands at Bryn 12:40-12:42; R13 leaves
/// 12:35 and reaches signal 8553.1 at 12:36. R15's line has the signals
/// when `r15_signalled`.
fn r15_ahead_of_r13(
    net: &Romeriksporten,
    r15_signalled: bool,
) -> (Vec<TrainJourney>, SerializableConflictContext) {
    let (r15, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.west("R15 2130", r15, at(12, 30, 0), 120),
        net.west("R13 1335", r13, at(12, 35, 0), 60),
    ];
    let signalled: &[uuid::Uuid] = if r15_signalled { &[r15, r13] } else { &[r13] };
    let ctx = net.context(&[r15, r13], signalled);
    (journeys, ctx)
}

#[test]
fn a_train_waits_at_a_path_signal_until_the_train_ahead_has_left_the_shared_segments() {
    // R15's tail leaves segment 3 when its head is 400 m + 200 m past
    // Bryn, 36 s after it leaves at 12:42.
    let net = romeriksporten();
    let (journeys, ctx) = r15_ahead_of_r13(&net, true);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let waits = waits_of(&conflicts, "R13 1335");
    assert_eq!(waits.len(), 1, "{conflicts:#?}");
    let wait = waits[0];
    assert_eq!(wait.journey2_id, "R15 2130");
    assert_eq!(wait.time, at(12, 36, 0));
    assert_eq!(wait.overlap_s, 396);
    assert_eq!(wait.edge_index, Some(net.tunnel.index()));
    assert_eq!(
        (wait.station1_idx, wait.station2_idx),
        (position(&net.graph, net.lillestrom), position(&net.graph, net.bryn))
    );
    assert_eq!(wait.segment1_times, Some((at(12, 36, 0), at(12, 42, 36))));
    assert_eq!(
        wait.segment2_times,
        Some((at(12, 31, 0), at(12, 42, 36))),
        "R15 holds segment 3 from its own signal"
    );
}

#[test]
fn a_train_ahead_holds_each_segment_it_enters_until_it_has_left_the_path() {
    // Without signals on its line R15 holds each segment from entering it:
    // at 12:36 only the tunnel, and Bryn and the track past it after that.
    let net = romeriksporten();
    let (journeys, ctx) = r15_ahead_of_r13(&net, false);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let waits = waits_of(&conflicts, "R13 1335");
    assert_eq!(waits.len(), 1, "{conflicts:#?}");
    assert_eq!(waits[0].overlap_s, 396);
    assert_eq!(waits[0].segment2_times, Some((at(12, 40, 0), at(12, 42, 36))));
}

#[test]
fn booked_gaps_above_the_headway_can_still_wait_at_a_path_signal() {
    let net = romeriksporten();
    let (journeys, ctx) = r15_ahead_of_r13(&net, true);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(of_type(&conflicts, ConflictType::Headway).is_empty(), "{conflicts:#?}");
    assert_eq!(of_type(&conflicts, ConflictType::PathBlocked).len(), 1, "{conflicts:#?}");
}

#[test]
fn waits_shorter_than_the_minimum_path_wait_are_not_reported() {
    // R13 reaches 8553.1 at 12:42:26, 10 s before R15's tail leaves
    // segment 3.
    let net = romeriksporten();
    let (r15, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.west("R15 2130", r15, at(12, 30, 0), 120),
        net.west("R13 1341", r13, at(12, 41, 26), 60),
    ];
    let mut ctx = net.context(&[r15, r13], &[r15, r13]);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(waits_of(&conflicts, "R13 1341").is_empty(), "{conflicts:#?}");

    ctx.minimum_path_wait_secs = 0;
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let waits = waits_of(&conflicts, "R13 1341");
    assert_eq!(waits.len(), 1, "{conflicts:#?}");
    assert_eq!(waits[0].overlap_s, 10);
}

/// R15's segments with Bryn platform (id 2) near a stop with alternative
/// platforms, and its own ids past Bryn, so it shares only the tunnel and
/// the platform with R13.
fn r15_with_alt_platform(net: &Romeriksporten) -> ResolvedPaths {
    let mut paths = net.paths(true);
    paths.segments[1].alt = true;
    paths.segments[2].id = 30;
    paths.segments[3].id = 40;
    paths
}

/// R15 on `r15` and R13 on `r13`, westbound, the first leaving Lillestrøm
/// at `first` and standing two minutes at Bryn, the second five minutes
/// later; R15 has `r15_with_alt_platform`.
fn alt_platform_pair(
    net: &Romeriksporten,
    (r15, r13): (uuid::Uuid, uuid::Uuid),
    (first, second): (&str, &str),
) -> (Vec<TrainJourney>, SerializableConflictContext) {
    let line_of = |name: &str| if name.starts_with("R15") { r15 } else { r13 };
    let journeys = vec![
        net.west(first, line_of(first), at(12, 30, 0), 120),
        net.west(second, line_of(second), at(12, 35, 0), 60),
    ];
    let mut ctx = net.context(&[r15, r13], &[r15, r13]);
    ctx.path_blocks.insert(r15, r15_with_alt_platform(net));
    (journeys, ctx)
}

#[test]
fn a_train_holds_a_segment_near_a_stop_with_alternative_platforms() {
    // R15 holds Bryn platform from 8553.1 until its tail is 200 m past
    // Bryn at 12:42:12, though it never waits for it itself.
    let net = romeriksporten();
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let (journeys, ctx) = alt_platform_pair(&net, lines, ("R15 2130", "R13 1335"));
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let waits = waits_of(&conflicts, "R13 1335");
    assert_eq!(waits.len(), 1, "{conflicts:#?}");
    assert_eq!(waits[0].overlap_s, 372);
}

#[test]
fn a_train_does_not_wait_for_a_segment_near_a_stop_with_alternative_platforms() {
    // R15 needs only the tunnel, which R13 leaves at 12:39:57.
    let net = romeriksporten();
    let lines = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let (journeys, ctx) = alt_platform_pair(&net, lines, ("R13 1330", "R15 2135"));
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let waits = waits_of(&conflicts, "R15 2135");
    assert_eq!(waits.len(), 1, "{conflicts:#?}");
    assert_eq!(waits[0].overlap_s, 237);
}

/// Line `line`'s track segments `segments` and no signals.
fn unsignalled(ctx: &mut SerializableConflictContext, line: uuid::Uuid, segments: Vec<ResolvedPathSegment>) {
    ctx.path_blocks.insert(line, ResolvedPaths { segments, blocks: Vec::new(), stands: Vec::new() });
    ctx.train_lengths_m.insert(line, PATH_TRAIN_M);
}

/// R14 ends its run at Bryn at 12:40 and stands there until 12:50 on the
/// tunnel segment (id 1) and the last 260 m of the tunnel (id 2), `alt`
/// when `alt_end`. R13 leaves Lillestrøm at 12:44 and reaches 8553.1 at
/// 12:45, its block reserving `needs` of the westbound segments. R13's
/// waits.
fn waits_behind_a_train_standing_at_bryn(alt_end: bool, needs: &[usize]) -> Vec<i64> {
    let net = romeriksporten();
    let (r14, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let standing = journey(
        "R14 1430",
        r14,
        true,
        &[
            (net.lillestrom, at(12, 30, 0), at(12, 30, 0)),
            (net.bryn, at(12, 40, 0), at(12, 50, 0)),
        ],
        vec![leg(net.tunnel, 0, 0, 0)],
    );
    let journeys = vec![standing, net.west("R13 1344", r13, at(12, 44, 0), 60)];
    let mut ctx = net.context(&[r13], &[r13]);
    if let Some(paths) = ctx.path_blocks.get_mut(&r13) {
        paths.blocks[0].segments = needs.to_vec();
    }
    let mut end = path_segment(
        2,
        anchor_at(net.lillestrom, net.tunnel, 0.98),
        anchor_at(net.lillestrom, net.tunnel, 1.0),
    );
    end.alt = alt_end;
    let tunnel = path_segment(
        1,
        anchor_at(net.lillestrom, net.tunnel, 0.05),
        anchor_at(net.lillestrom, net.tunnel, 0.98),
    );
    unsignalled(&mut ctx, r14, vec![tunnel, end]);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    waits_of(&conflicts, "R13 1344").iter().map(|c| c.overlap_s).collect()
}

#[test]
fn a_train_standing_at_the_end_of_its_run_holds_the_track_under_it_until_it_leaves() {
    assert_eq!(waits_behind_a_train_standing_at_bryn(false, &[0, 1, 2]), [300]);
}

#[test]
fn a_train_standing_at_the_end_of_its_run_lets_go_of_track_it_has_cleared() {
    // Its tail left the tunnel segment at 12:39:57.
    assert!(waits_behind_a_train_standing_at_bryn(false, &[0]).is_empty());
}

#[test]
fn a_train_standing_at_the_end_of_its_run_lets_go_of_alt_track_on_arriving() {
    assert!(waits_behind_a_train_standing_at_bryn(true, &[0, 1, 2]).is_empty());
}

#[test]
fn a_train_laying_over_at_its_first_stop_holds_the_track_there_unless_it_is_alt() {
    // R14 arrives at Bryn at 12:40 and leaves for Oslo S at 12:50; its tail
    // leaves the first 400 m (id 3) at 12:50:36. R13 needs id 3 at 12:45.
    let waits = |alt: bool| {
        let net = romeriksporten();
        let (r14, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let from_bryn = journey(
            "R14 1450",
            r14,
            true,
            &[
                (net.bryn, at(12, 40, 0), at(12, 50, 0)),
                (net.oslo, at(12, 54, 0), at(12, 54, 0)),
            ],
            vec![leg(net.city, 0, 0, 0)],
        );
        let journeys = vec![from_bryn, net.west("R13 1344", r13, at(12, 44, 0), 60)];
        let mut ctx = net.context(&[r13], &[r13]);
        let mut platform_end = path_segment(
            3,
            anchor_at(net.bryn, net.city, 0.0),
            anchor_at(net.bryn, net.city, 0.1),
        );
        platform_end.alt = alt;
        unsignalled(&mut ctx, r14, vec![platform_end]);
        let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
        waits_of(&conflicts, "R13 1344").iter().map(|c| c.overlap_s).collect::<Vec<_>>()
    };
    assert_eq!(waits(false), [336]);
    assert!(waits(true).is_empty());
}

#[test]
fn a_segment_that_is_a_point_at_a_station_is_held_while_the_train_stands_there() {
    // R15 stands at Bryn 12:40-12:42 on id 2, written as a point at Bryn
    // at the end of Lillestrøm - Bryn or the start of Bryn - Oslo S; its
    // tail leaves Bryn at 12:42:12. R13 reaches 8553.1 at 12:41.
    let net = romeriksporten();
    for point in [
        anchor_at(net.lillestrom, net.tunnel, 1.0),
        anchor_at(net.bryn, net.city, 0.0),
    ] {
        let (r15, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let journeys = vec![
            net.west("R15 2130", r15, at(12, 30, 0), 120),
            net.west("R13 1340", r13, at(12, 40, 0), 60),
        ];
        let mut ctx = net.context(&[r13], &[r13]);
        unsignalled(&mut ctx, r15, vec![path_segment(2, point, point)]);
        let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
        let waits: Vec<i64> = waits_of(&conflicts, "R13 1340").iter().map(|c| c.overlap_s).collect();
        assert_eq!(waits, [72], "{conflicts:#?}");
    }
}

/// R15, 300 m long, stands at Bryn 12:40-12:42 (or, when `ends_at_bryn`,
/// ends its run there, its platform segment ending at Bryn, and stays
/// until 12:50), and R13 reaches 8553.1 at 12:40:30 needing `needs`. R15's
/// line lists the segments at `listed` as the track it stands on at Bryn,
/// and none when that is empty. R13's waits.
fn waits_behind_r15_at_bryn(listed: &[usize], ends_at_bryn: bool, needs: &[usize]) -> Vec<i64> {
    let net = romeriksporten();
    let (r15, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let standing = if ends_at_bryn {
        journey(
            "R15 2130",
            r15,
            true,
            &[
                (net.lillestrom, at(12, 30, 0), at(12, 30, 0)),
                (net.bryn, at(12, 40, 0), at(12, 50, 0)),
            ],
            vec![leg(net.tunnel, 0, 0, 0)],
        )
    } else {
        net.west("R15 2130", r15, at(12, 30, 0), 120)
    };
    let journeys = vec![standing, net.west("R13 1339", r13, at(12, 39, 30), 60)];
    let mut ctx = net.context(&[r15, r13], &[r13]);
    ctx.train_lengths_m.insert(r15, 300.0);
    if let Some(paths) = ctx.path_blocks.get_mut(&r13) {
        paths.blocks[0].segments = needs.to_vec();
    }
    if let Some(paths) = ctx.path_blocks.get_mut(&r15).filter(|_| ends_at_bryn) {
        paths.segments[1].exit = anchor_at(net.lillestrom, net.tunnel, 1.0);
    }
    if let Some(paths) = ctx.path_blocks.get_mut(&r15).filter(|_| !listed.is_empty()) {
        paths.stands = vec![ResolvedStand {
            forward: true,
            at: anchor_at(net.lillestrom, net.tunnel, 1.0),
            segments: listed.to_vec(),
        }];
    }
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    waits_of(&conflicts, "R13 1339").iter().map(|c| c.overlap_s).collect()
}

#[test]
fn a_train_standing_at_a_stop_holds_the_track_its_line_lists_there() {
    // Its tail leaves the platform 300 m past Bryn at 12:42:18, and the
    // tunnel segment, which ends 260 m short of Bryn, at 12:42:02.
    assert_eq!(waits_behind_r15_at_bryn(&[1], false, &[1]), [108]);
    assert_eq!(waits_behind_r15_at_bryn(&[0, 1], false, &[0]), [92]);
}

#[test]
fn a_train_standing_at_a_stop_lets_go_of_track_its_line_does_not_list_there() {
    // The tunnel segment ends 260 m short of Bryn, under the 300 m train.
    // Without stop segments R15 holds it until its tail leaves at 12:42:02.
    assert!(waits_behind_r15_at_bryn(&[1], false, &[0]).is_empty());
    assert_eq!(waits_behind_r15_at_bryn(&[], false, &[0]), [92]);
}

#[test]
fn a_train_at_the_end_of_its_run_keeps_only_the_listed_track_until_it_leaves() {
    assert_eq!(waits_behind_r15_at_bryn(&[1], true, &[1]), [570]);
    assert!(waits_behind_r15_at_bryn(&[1], true, &[0]).is_empty());
}

#[test]
fn a_train_at_its_first_stop_holds_the_listed_track_from_arriving() {
    // R14 arrives at Bryn at 12:40 and leaves at 12:50; its tail leaves the
    // first 400 m (id 3) at 12:50:36. R13 needs id 3 at 12:45. R14's line
    // lists the segment at `listed` as the track it stands on at Bryn.
    let waits = |listed: usize| {
        let net = romeriksporten();
        let (r14, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let from_bryn = journey(
            "R14 1450",
            r14,
            true,
            &[
                (net.bryn, at(12, 40, 0), at(12, 50, 0)),
                (net.oslo, at(12, 54, 0), at(12, 54, 0)),
            ],
            vec![leg(net.city, 0, 0, 0)],
        );
        let journeys = vec![from_bryn, net.west("R13 1344", r13, at(12, 44, 0), 60)];
        let mut ctx = net.context(&[r13], &[r13]);
        let platform_end = path_segment(3, anchor_at(net.bryn, net.city, 0.0), anchor_at(net.bryn, net.city, 0.1));
        let other = path_segment(9, anchor_at(net.bryn, net.city, 0.1), anchor_at(net.bryn, net.city, 1.0));
        unsignalled(&mut ctx, r14, vec![platform_end, other]);
        if let Some(paths) = ctx.path_blocks.get_mut(&r14) {
            paths.stands = vec![ResolvedStand {
                forward: true,
                at: anchor_at(net.bryn, net.city, 0.0),
                segments: vec![listed],
                }];
        }
        let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
        waits_of(&conflicts, "R13 1344").iter().map(|c| c.overlap_s).collect::<Vec<_>>()
    };
    assert_eq!(waits(0), [336]);
    assert!(waits(1).is_empty());
}

#[test]
fn platforms_of_lines_that_list_where_their_trains_stand_are_left_to_the_path_block_check() {
    // R15 stands at Bryn platform 1 until 12:42; R13 arrives there at 12:41.
    // With stop segments on only one line the platform check still runs.
    let platform_conflicts = |listing: &[bool]| {
        let net = romeriksporten();
        let (r15, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
        let journeys = vec![
            net.west("R15 2130", r15, at(12, 30, 0), 120),
            net.west("R13 1331", r13, at(12, 31, 0), 60),
        ];
        let mut ctx = context(&net.graph);
        for (&line, _) in [r15, r13].iter().zip(listing).filter(|(_, &listed)| listed) {
            let mut paths = net.paths(false);
            paths.stands = vec![ResolvedStand {
                forward: true,
                at: anchor_at(net.lillestrom, net.tunnel, 1.0),
                segments: vec![1],
            }];
            ctx.path_blocks.insert(line, paths);
        }
        let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
        of_type(&conflicts, ConflictType::PlatformViolation).len()
    };
    assert!(platform_conflicts(&[false, false]) > 0);
    assert!(platform_conflicts(&[true, false]) > 0);
    assert_eq!(platform_conflicts(&[true, true]), 0);
}

#[test]
fn a_segment_no_signal_covers_is_held_only_from_entering_it() {
    // L1 has no signals and leaves Lillestrøm 30 s after R13, entering the
    // tunnel segment as R13 reaches 8553.1: it holds nothing before that.
    let net = romeriksporten();
    let (r13, l1) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.west("R13 1335", r13, at(12, 35, 0), 60),
        net.west("L1 2335", l1, at(12, 35, 30), 30),
    ];
    let ctx = net.context(&[r13, l1], &[r13]);
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(waits_of(&conflicts, "R13 1335").is_empty(), "{conflicts:#?}");
}

#[test]
fn a_run_ending_inside_a_block_needs_only_the_segments_it_reaches() {
    // R13 2 ends at Bryn; L2 starts there at 12:35:50 and is on segment 3
    // when R13 2 reaches 8553.1 at 12:36. The full R13 waits for it.
    let net = romeriksporten();
    let (r13, l2) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let short = journey(
        "R13 2335",
        r13,
        true,
        &[
            (net.lillestrom, at(12, 35, 0), at(12, 35, 0)),
            (net.bryn, at(12, 45, 0), at(12, 45, 0)),
        ],
        vec![leg(net.tunnel, 0, 0, 0)],
    );
    let full = net.west("R13 1335", r13, at(12, 35, 0), 60);
    let from_bryn = journey(
        "L2 2235",
        l2,
        true,
        &[
            (net.bryn, at(12, 35, 50), at(12, 35, 50)),
            (net.oslo, at(12, 39, 50), at(12, 39, 50)),
        ],
        vec![leg(net.city, 0, 0, 0)],
    );
    let ctx = net.context(&[r13, l2], &[r13]);
    let (conflicts, _) = detect_line_conflicts(&[short, from_bryn.clone()], &ctx);
    assert!(waits_of(&conflicts, "R13 2335").is_empty(), "{conflicts:#?}");
    let (conflicts, _) = detect_line_conflicts(&[full, from_bryn], &ctx);
    assert_eq!(waits_of(&conflicts, "R13 1335").len(), 1, "{conflicts:#?}");
}

#[test]
fn headway_inside_a_path_block_is_left_to_the_path_block_check() {
    // Two westbound trains a minute apart break the headway in the tunnel
    // and on to Oslo S; R13's path block covers only the tunnel and Bryn's
    // platform.
    let net = romeriksporten();
    let (r15, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.west("R15 2130", r15, at(12, 30, 0), 0),
        net.west("R13 1331", r13, at(12, 31, 0), 0),
    ];
    let mut ctx = net.context(&[r15, r13], &[]);
    let tunnel_only = path_signal(
        "8553.1",
        anchor_at(net.lillestrom, net.tunnel, 0.1),
        &[net.tunnel, net.city],
        &[0, 1],
    );
    if let Some(paths) = ctx.path_blocks.get_mut(&r13) {
        paths.blocks = vec![tunnel_only];
    }
    let headway_edges = |conflicts: &[Conflict]| {
        of_type(conflicts, ConflictType::Headway)
            .iter()
            .map(|c| c.edge_index)
            .collect::<Vec<_>>()
    };
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert_eq!(headway_edges(&conflicts), [Some(net.city.index())], "{conflicts:#?}");
    assert_eq!(waits_of(&conflicts, "R13 1331").len(), 1, "{conflicts:#?}");
    let mut received = Vec::new();
    detect_line_conflicts_into(&journeys, &ctx, |conflict| received.push(conflict));
    assert_eq!(received, conflicts);

    let (unblocked, _) = detect_line_conflicts(&journeys, &context(&net.graph));
    assert_eq!(headway_edges(&unblocked).len(), 2, "{unblocked:#?}");
}

#[test]
fn headway_stays_inside_a_path_block_with_nothing_to_wait_for() {
    // R13's block covers only the tunnel segment, near a stop with
    // alternative platforms, so the tunnel keeps its headway check.
    let net = romeriksporten();
    let (r15, r13) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.west("R15 2130", r15, at(12, 30, 0), 0),
        net.west("R13 1331", r13, at(12, 31, 0), 0),
    ];
    let mut ctx = net.context(&[r15, r13], &[]);
    if let Some(paths) = ctx.path_blocks.get_mut(&r13) {
        paths.segments[0].alt = true;
        paths.blocks = vec![path_signal(
            "8553.1",
            anchor_at(net.lillestrom, net.tunnel, 0.1),
            &[net.tunnel],
            &[0],
        )];
    }
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let mut edges: Vec<Option<usize>> = of_type(&conflicts, ConflictType::Headway)
        .iter()
        .map(|c| c.edge_index)
        .collect();
    edges.sort_unstable();
    assert_eq!(edges, [Some(net.tunnel.index()), Some(net.city.index())], "{conflicts:#?}");
}

/// F2's run from Vestby to Sonsveien.
const F2_VESTBY_SONSVEIEN_S: i64 = 160;

/// Two trains southbound over one section on track 0: R21 stopping, F2
/// running through from Vestby, so F2's journey starts first. `tracks` is
/// the section's track layout.
fn f2_past_r21(
    tracks: Vec<Track>,
    r21: (NaiveDateTime, NaiveDateTime),
    f2: (NaiveDateTime, NaiveDateTime),
) -> (RailwayGraph, EdgeIndex, Vec<TrainJourney>, uuid::Uuid) {
    let mut graph = RailwayGraph::new();
    let vestby = station(&mut graph, "Vestby", false, &[None, None]);
    let sonsveien = station(&mut graph, "Sonsveien", false, &[None, None]);
    let kambo = station(&mut graph, "Kambo", false, &[None, None]);
    let approach = graph.add_track(vestby, sonsveien, double(), Some(10.2));
    let edge = graph.add_track(sonsveien, kambo, tracks, Some(4.6));
    let f2_line = uuid::Uuid::new_v4();
    let (leave, arrive) = r21;
    let r21_run = journey(
        "R21 0016",
        uuid::Uuid::new_v4(),
        true,
        &[(sonsveien, leave, leave), (kambo, arrive, arrive)],
        vec![leg(edge, 0, 0, 0)],
    );
    let (leave, arrive) = f2;
    let vestby_leave = leave - chrono::Duration::seconds(F2_VESTBY_SONSVEIEN_S);
    let f2_run = journey(
        "F2 0003",
        f2_line,
        true,
        &[(vestby, vestby_leave, vestby_leave), (sonsveien, leave, leave), (kambo, arrive, arrive)],
        vec![leg(approach, 1, 0, 0), leg(edge, 0, 0, 0)],
    );
    let journeys = vec![r21_run, f2_run];
    (graph, edge, journeys, f2_line)
}

#[test]
fn a_train_passing_another_just_before_the_next_station_overtakes() {
    // F2 passes R21 16 s before it reaches Kambo, inside the station margin,
    // and never comes within the headway of it at either end.
    let (graph, _, journeys, _) =
        f2_past_r21(double(), (at(8, 24, 35), at(8, 27, 22)), (at(8, 25, 51), at(8, 26, 57)));
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&graph));
    let overtaking = of_type(&conflicts, ConflictType::Overtaking);
    assert_eq!(overtaking.len(), 1, "{conflicts:#?}");
    // R21 speeds up from Sonsveien, then runs faster than its average.
    assert_eq!(chrono::Timelike::with_nanosecond(&overtaking[0].time, 0), Some(at(8, 26, 37)));
    assert_eq!(
        (overtaking[0].journey1_id.as_str(), overtaking[0].journey2_id.as_str()),
        ("R21 0016", "F2 0003"),
        "the train passed first"
    );
    assert!(of_type(&conflicts, ConflictType::Headway).is_empty(), "{conflicts:#?}");
}

#[test]
fn a_pass_on_single_track_inside_a_path_block_edge_is_an_overtaking() {
    // F2's path signal at the start of Alvangen - Nol reserves only the
    // first tenth of the section, where VT1 has already gone. F2 then
    // passes VT1 on the open track.
    let (graph, edge, journeys, f2_line) =
        f2_past_r21(single(), (at(17, 34, 30), at(17, 37, 42)), (at(17, 36, 2), at(17, 37, 23)));
    let mut ctx = context(&graph);
    let from = graph.graph.edge_endpoints(edge).expect("edge").0;
    ctx.path_blocks.insert(
        f2_line,
        ResolvedPaths {
            segments: vec![path_segment(1, anchor_at(from, edge, 0.0), anchor_at(from, edge, 0.1))],
            blocks: vec![path_signal("1756.2", anchor_at(from, edge, 0.05), &[edge], &[0])],
            stands: Vec::new(),
        },
    );
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert_eq!(of_type(&conflicts, ConflictType::Overtaking).len(), 1, "{conflicts:#?}");
    assert!(of_type(&conflicts, ConflictType::BlockViolation).is_empty(), "{conflicts:#?}");
    assert!(of_type(&conflicts, ConflictType::PathBlocked).is_empty(), "{conflicts:#?}");
}

#[test]
fn trains_entering_a_section_together_break_the_headway_without_overtaking() {
    let (graph, _, journeys, _) =
        f2_past_r21(double(), (at(8, 24, 35), at(8, 27, 22)), (at(8, 24, 35), at(8, 25, 41)));
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&graph));
    assert!(of_type(&conflicts, ConflictType::Overtaking).is_empty(), "{conflicts:#?}");
    assert_eq!(of_type(&conflicts, ConflictType::Headway).len(), 1, "{conflicts:#?}");
}

#[test]
fn a_follower_that_does_not_pass_on_single_track_is_a_block_violation() {
    let (graph, _, journeys, _) =
        f2_past_r21(single(), (at(17, 34, 30), at(17, 37, 42)), (at(17, 36, 2), at(17, 38, 0)));
    let (conflicts, _) = detect_line_conflicts(&journeys, &context(&graph));
    assert_eq!(of_type(&conflicts, ConflictType::BlockViolation).len(), 1, "{conflicts:#?}");
    assert!(of_type(&conflicts, ConflictType::Overtaking).is_empty(), "{conflicts:#?}");
}

/// One train over the edge of [`pass_over`]: when it leaves or passes the
/// first station and reaches the second, and whether it stands at each.
#[derive(Debug, Clone, Copy)]
struct OverEdge {
    name: &'static str,
    leave: NaiveDateTime,
    reach: NaiveDateTime,
    from_stand: bool,
    to_stop: bool,
}

/// What the sidecar says about the track two trains run on over the edge.
#[derive(Debug, Clone, Copy)]
enum SharedTrack {
    /// The lines have no track segments.
    Unknown,
    /// Both lines' segments have the same id from the first fraction of
    /// the edge to the second, and their own ids before and after.
    Between(f64, f64),
    /// The lines' segments never have the same id.
    Separate,
}

const STAND_S: i64 = 30;
const NEIGHBOUR_RUN_S: i64 = 60;

/// A journey over Before - From - To - After running `train` over From - To.
fn over_edge(
    train: OverEdge,
    line: uuid::Uuid,
    (before, from, to, after): (NodeIndex, NodeIndex, NodeIndex, NodeIndex),
    (approach, edge, onward): (EdgeIndex, EdgeIndex, EdgeIndex),
) -> TrainJourney {
    let seconds = chrono::Duration::seconds;
    let mut stops = Vec::new();
    let mut legs = Vec::new();
    if train.from_stand {
        stops.push((from, train.leave - seconds(STAND_S), train.leave));
    } else {
        let earlier = train.leave - seconds(NEIGHBOUR_RUN_S);
        stops.push((before, earlier, earlier));
        stops.push((from, train.leave, train.leave));
        legs.push(leg(approach, 0, 0, 0));
    }
    legs.push(leg(edge, 0, 0, 0));
    if train.to_stop {
        stops.push((to, train.reach, train.reach + seconds(STAND_S)));
    } else {
        let later = train.reach + seconds(NEIGHBOUR_RUN_S);
        stops.push((to, train.reach, train.reach));
        stops.push((after, later, later));
        legs.push(leg(onward, 0, 0, 0));
    }
    journey(train.name, line, true, &stops, legs)
}

/// The conflicts of two trains over a single-track edge of `km`, the first
/// stretch of the lines' track segments their own.
fn pass_over(km: f64, trains: [OverEdge; 2], shared: SharedTrack) -> Vec<Conflict> {
    pass_over_with(km, trains, shared, &Signals::default())
}

/// What else the context of [`pass_over_with`] has.
#[derive(Debug, Default)]
struct Signals<'a> {
    /// Positions of the second line's track segments that a signal of its
    /// at the start of the edge reserves.
    second_reserves: &'a [usize],
    /// The minimum headway, when not the default.
    headway_s: Option<i64>,
}

/// [`pass_over`] with signals and a headway.
fn pass_over_with(km: f64, trains: [OverEdge; 2], shared: SharedTrack, signals: &Signals) -> Vec<Conflict> {
    let mut graph = RailwayGraph::new();
    let before = station(&mut graph, "Before", false, &[None, None]);
    let from = station(&mut graph, "From", false, &[None, None]);
    let to = station(&mut graph, "To", false, &[None, None]);
    let after = station(&mut graph, "After", false, &[None, None]);
    let approach = graph.add_track(before, from, double(), Some(1.0));
    let edge = graph.add_track(from, to, single(), Some(km));
    let onward = graph.add_track(to, after, double(), Some(1.0));
    let lines = [uuid::Uuid::new_v4(), uuid::Uuid::new_v4()];
    let journeys: Vec<TrainJourney> = trains
        .iter()
        .zip(lines)
        .map(|(&train, line)| over_edge(train, line, (before, from, to, after), (approach, edge, onward)))
        .collect();
    let mut ctx = context(&graph);
    if let Some(headway_s) = signals.headway_s {
        ctx.minimum_headway_secs = headway_s;
    }
    let at = |fraction| anchor_at(from, edge, fraction);
    for (own, line) in (0..).step_by(10).zip(lines) {
        let segments = match shared {
            SharedTrack::Unknown => continue,
            SharedTrack::Between(join, leave) => vec![
                path_segment(own + 1, at(0.0), at(join)),
                path_segment(1, at(join), at(leave)),
                path_segment(own + 2, at(leave), at(1.0)),
            ],
            SharedTrack::Separate => vec![path_segment(own + 1, at(0.0), at(1.0))],
        };
        let blocks = if line == lines[1] && !signals.second_reserves.is_empty() {
            vec![path_signal("1.1", at(0.0), &[edge], signals.second_reserves)]
        } else {
            Vec::new()
        };
        ctx.path_blocks.insert(line, ResolvedPaths { segments, blocks, stands: Vec::new() });
    }
    detect_line_conflicts(&journeys, &ctx).0
}

/// Alvangen - Nol, 5.6 km. VT1 and VT6 share its track from 537 m, and VT1
/// and F2 from the same place, by the lines' track segments.
const ALVANGEN_NOL_KM: f64 = 5.6;
const VT6_SHARES_ALVANGEN_NOL: SharedTrack = SharedTrack::Between(0.096, 0.981);
const F2_SHARES_ALVANGEN_NOL: SharedTrack = SharedTrack::Between(0.096, 0.973);

/// VT1 from its stand at Alvangen at 17:34:30 or 17:49:30, at Nol 192 s
/// later.
fn vt1_from_alvangen(h: u32, m: u32) -> OverEdge {
    let leave = at(h, m, 30);
    OverEdge {
        name: "VT1 0097",
        leave,
        reach: leave + chrono::Duration::seconds(192),
        from_stand: true,
        to_stop: true,
    }
}

fn overtakings(conflicts: &[Conflict]) -> usize {
    of_type(conflicts, ConflictType::Overtaking).len()
}

#[test]
fn a_through_train_that_reaches_a_starting_train_on_shared_track_overtakes() {
    // F2 runs through Alvangen 92 s after VT1 leaves it (nsb-wip-f2r21).
    let f2 = OverEdge {
        name: "F2 0011",
        leave: at(17, 36, 2),
        reach: at(17, 37, 23),
        from_stand: false,
        to_stop: false,
    };
    let conflicts = pass_over(ALVANGEN_NOL_KM, [vt1_from_alvangen(17, 34), f2], F2_SHARES_ALVANGEN_NOL);
    assert_eq!(overtakings(&conflicts), 1, "{conflicts:#?}");
}

#[test]
fn a_through_train_past_a_starting_train_before_their_tracks_join_does_not_overtake() {
    // VT6 runs through Alvangen 20 s after VT1 leaves its own platform
    // track, and reaches the join at 537 m while VT1 is still speeding up.
    let vt6 = OverEdge {
        name: "VT6 0025",
        leave: at(17, 49, 50),
        reach: at(17, 51, 41),
        from_stand: false,
        to_stop: false,
    };
    let conflicts = pass_over(ALVANGEN_NOL_KM, [vt1_from_alvangen(17, 49), vt6], VT6_SHARES_ALVANGEN_NOL);
    assert_eq!(overtakings(&conflicts), 0, "{conflicts:#?}");
    // On the edge's whole length the times cross.
    let conflicts = pass_over(ALVANGEN_NOL_KM, [vt1_from_alvangen(17, 49), vt6], SharedTrack::Unknown);
    assert_eq!(overtakings(&conflicts), 1, "{conflicts:#?}");
}

#[test]
fn a_through_train_just_behind_a_starting_one_reaches_the_join_first() {
    // F2 runs through Alvangen 2 s after VT1 leaves.
    let f2 = OverEdge {
        name: "F2 0011",
        leave: at(17, 34, 32),
        reach: at(17, 35, 53),
        from_stand: false,
        to_stop: false,
    };
    let conflicts = pass_over(ALVANGEN_NOL_KM, [vt1_from_alvangen(17, 34), f2], F2_SHARES_ALVANGEN_NOL);
    assert_eq!(overtakings(&conflicts), 0, "{conflicts:#?}");
}

#[test]
fn a_through_train_passing_a_stopping_one_between_stations_overtakes() {
    // F2 runs through Sonsveien 76 s after R21 leaves it, both on one track.
    let r21 = OverEdge {
        name: "R21 0016",
        leave: at(8, 24, 35),
        reach: at(8, 27, 22),
        from_stand: true,
        to_stop: true,
    };
    let f2 = OverEdge {
        name: "F2 0003",
        leave: at(8, 25, 51),
        reach: at(8, 26, 57),
        from_stand: false,
        to_stop: false,
    };
    let conflicts = pass_over(4.6, [r21, f2], SharedTrack::Between(0.05, 0.95));
    assert_eq!(overtakings(&conflicts), 1, "{conflicts:#?}");
}

#[test]
fn trains_starting_a_minute_apart_overtake_where_the_second_is_faster() {
    // R22 leaves Oslo S at 06:11 for Ski, F2 a minute later, on the track
    // they share from 0.7 km to 21.6 km of 22.7 km.
    let r22 = OverEdge {
        name: "R22 0004",
        leave: at(6, 11, 0),
        reach: at(6, 20, 22),
        from_stand: true,
        to_stop: true,
    };
    let f2 = OverEdge {
        name: "F2 0001",
        leave: at(6, 12, 0),
        reach: at(6, 19, 32),
        from_stand: true,
        to_stop: false,
    };
    let conflicts = pass_over(22.73, [r22, f2], SharedTrack::Between(0.030, 0.952));
    assert_eq!(overtakings(&conflicts), 1, "{conflicts:#?}");
}

/// Ski - Oslo S, 22.7 km, and the track F2 and R21 share on it from 0.7 km
/// to 21.7 km, from export 20261214z with the 20261214w sidecar.
const SKI_OSLO_KM: f64 = 22.734;
const F2_SHARES_SKI_OSLO: SharedTrack = SharedTrack::Between(0.030, 0.952);
const OWNER_HEADWAY_S: i64 = 20;

fn headways(conflicts: &[Conflict]) -> Vec<&Conflict> {
    of_type(conflicts, ConflictType::Headway)
}

#[test]
fn a_through_train_that_ends_behind_a_starting_one_follows_it_too_close() {
    // R21 leaves its stand at Ski at 09:28:41 and F2 runs through at
    // 09:31:14; F2 reaches Oslo S first, but on its own platform track. At
    // the end of the shared track it is 2.4 s behind R21.
    let r21 = OverEdge {
        name: "R21 0004",
        leave: at(9, 28, 41),
        reach: at(9, 38, 11),
        from_stand: true,
        to_stop: true,
    };
    let f2 = OverEdge {
        name: "F2 0002",
        leave: at(9, 31, 14),
        reach: at(9, 38, 7),
        from_stand: false,
        to_stop: true,
    };
    let signals = Signals { headway_s: Some(OWNER_HEADWAY_S), ..Signals::default() };
    let conflicts = pass_over_with(SKI_OSLO_KM, [r21, f2], F2_SHARES_SKI_OSLO, &signals);
    assert_eq!(overtakings(&conflicts), 0, "{conflicts:#?}");
    let headway = headways(&conflicts);
    assert_eq!(headway.len(), 1, "{conflicts:#?}");
    assert_eq!(headway[0].overlap_s, 17);
    assert_eq!(chrono::Timelike::with_nanosecond(&headway[0].time, 0), Some(at(9, 37, 47)));
}

/// F4 leaves its stand at Sandvika 20 s after R14 and gains on it to
/// Lysaker, 6.8 km, on the track they share from 0.2 km to 6.3 km. F4's
/// signal at Sandvika reserves the segments at `reserved`.
fn f4_behind_r14_to_lysaker(reserved: &[usize]) -> Vec<Conflict> {
    let r14 = OverEdge {
        name: "R14 0010",
        leave: at(17, 6, 10),
        reach: at(17, 9, 30),
        from_stand: true,
        to_stop: true,
    };
    let f4 = OverEdge {
        name: "F4 0008",
        leave: at(17, 6, 30),
        reach: at(17, 9, 45),
        from_stand: true,
        to_stop: true,
    };
    let signals = Signals { second_reserves: reserved, headway_s: Some(OWNER_HEADWAY_S) };
    pass_over_with(6.8, [r14, f4], SharedTrack::Between(0.029, 0.932), &signals)
}

#[test]
fn close_following_on_open_track_inside_a_path_block_edge_breaks_the_headway() {
    // F4's signal reserves only its platform track, so the shared track is
    // open: F4 ends it 15.4 s behind R14.
    let conflicts = f4_behind_r14_to_lysaker(&[0]);
    let headway = headways(&conflicts);
    assert_eq!(headway.len(), 1, "{conflicts:#?}");
    assert_eq!(headway[0].overlap_s, 4);
    // Where the signal reserves the shared track, the path block check
    // judges it.
    let conflicts = f4_behind_r14_to_lysaker(&[0, 1]);
    assert!(headways(&conflicts).is_empty(), "{conflicts:#?}");
}

#[test]
fn a_train_starting_behind_a_through_train_and_falling_back_follows_freely() {
    // R12 leaves its stand at Drammen 11 s after F5 runs through, joins its
    // track at 0.6 km and falls back to 19.2 s behind where the track it
    // shares with F5 ends.
    let f5 = OverEdge {
        name: "F5 0002",
        leave: at(5, 16, 52),
        reach: at(5, 18, 29),
        from_stand: false,
        to_stop: false,
    };
    let r12 = OverEdge {
        name: "R12 0001",
        leave: at(5, 17, 3),
        reach: at(5, 18, 53),
        from_stand: true,
        to_stop: true,
    };
    let signals = Signals { second_reserves: &[0], headway_s: Some(OWNER_HEADWAY_S) };
    let conflicts = pass_over_with(6.37, [f5, r12], SharedTrack::Between(0.124, 0.691), &signals);
    assert!(headways(&conflicts).is_empty(), "{conflicts:#?}");
}

#[test]
fn trains_on_separate_track_segments_do_not_overtake() {
    // L2 and R12 leave Oslo S 2 s apart for Nationaltheatret on tracks of
    // their own; the edge has one track.
    let l2 = OverEdge {
        name: "L2 0005",
        leave: at(8, 20, 0),
        reach: at(8, 21, 53),
        from_stand: true,
        to_stop: true,
    };
    let r12 = OverEdge {
        name: "R12 0012",
        leave: at(8, 20, 2),
        reach: at(8, 21, 39),
        from_stand: true,
        to_stop: true,
    };
    let conflicts = pass_over(1.83, [l2, r12], SharedTrack::Separate);
    assert_eq!(overtakings(&conflicts), 0, "{conflicts:#?}");
    let conflicts = pass_over(1.83, [l2, r12], SharedTrack::Unknown);
    assert_eq!(overtakings(&conflicts), 1, "{conflicts:#?}");
}

const F4_LENGTH_M: f64 = 326.1;
const R14_LENGTH_M: f64 = 214.0;

/// Nationaltheatret - Oslo S - Bryn. F4 ends its run at Oslo S standing
/// on platform track 615 (and 1268 past it); R14 stands on 615 on its way
/// through. Both lines' track from Nationaltheatret is segment 10 up to
/// 0.74 of the section, then 615. R14's signal at Nationaltheatret reserves
/// segment 10 only, a block balise ending its block, or 10 and 615 when
/// `signal_covers_platform`.
fn r14_behind_f4_at_oslo(signal_covers_platform: bool) -> Vec<Conflict> {
    let mut graph = RailwayGraph::new();
    let nationaltheatret = station(&mut graph, "Nationaltheatret", false, &[None, None]);
    let oslo = station(&mut graph, "Oslo S", false, &[None, None]);
    let bryn = station(&mut graph, "Bryn", false, &[None, None]);
    let tunnel = graph.add_track(nationaltheatret, oslo, double(), Some(1.83));
    let east = graph.add_track(oslo, bryn, double(), Some(CITY_KM));
    let (f4, r14) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        journey(
            "F4 0008",
            f4,
            true,
            &[(nationaltheatret, at(17, 12, 40), at(17, 12, 40)), (oslo, at(17, 14, 32), at(17, 19, 32))],
            vec![leg(tunnel, 0, 0, 0)],
        ),
        journey(
            "R14 0010",
            r14,
            true,
            &[
                (nationaltheatret, at(17, 14, 10), at(17, 14, 40)),
                (oslo, at(17, 16, 29), at(17, 17, 29)),
                (bryn, at(17, 21, 0), at(17, 21, 0)),
            ],
            vec![leg(tunnel, 0, 0, 0), leg(east, 0, 0, 0)],
        ),
    ];
    let on_tunnel = |fraction| anchor_at(nationaltheatret, tunnel, fraction);
    let approach = path_segment(10, on_tunnel(0.0), on_tunnel(0.74));
    let platform = path_segment(615, on_tunnel(0.74), on_tunnel(0.98));
    let at_oslo = on_tunnel(1.0);
    let mut ctx = context(&graph);
    ctx.path_blocks.insert(
        f4,
        ResolvedPaths {
            segments: vec![approach.clone(), platform.clone(), path_segment(1268, on_tunnel(0.98), at_oslo)],
            blocks: Vec::new(),
            stands: vec![ResolvedStand { forward: true, at: at_oslo, segments: vec![1, 2] }],
        },
    );
    let reserved: &[usize] = if signal_covers_platform { &[0, 1] } else { &[0] };
    ctx.path_blocks.insert(
        r14,
        ResolvedPaths {
            segments: vec![approach, platform, path_segment(616, anchor_at(oslo, east, 0.0), anchor_at(oslo, east, 1.0))],
            blocks: vec![path_signal("346.1", on_tunnel(0.0), &[tunnel], reserved)],
            stands: vec![ResolvedStand { forward: true, at: at_oslo, segments: vec![1] }],
        },
    );
    ctx.train_lengths_m.insert(f4, F4_LENGTH_M);
    ctx.train_lengths_m.insert(r14, R14_LENGTH_M);
    detect_line_conflicts(&journeys, &ctx).0
}

#[test]
fn a_train_waits_for_a_platform_track_another_train_stands_on_past_a_block_balise() {
    // R14 reaches track 615 at 17:16:00.66 and F4 leaves it at 17:19:32.
    let conflicts = r14_behind_f4_at_oslo(false);
    let waits = waits_of(&conflicts, "R14 0010");
    assert_eq!(waits.len(), 1, "{conflicts:#?}");
    assert_eq!(waits[0].journey2_id, "F4 0008");
    assert_eq!(waits[0].overlap_s, 211);
    // Where R14's signal reserves the platform track, its block check
    // reports the wait, once.
    let conflicts = r14_behind_f4_at_oslo(true);
    assert_eq!(waits_of(&conflicts, "R14 0010").len(), 1, "{conflicts:#?}");
}

#[test]
fn a_stand_on_open_track_waits_only_for_trains_standing_at_the_same_station() {
    // L2 stands at Nedre Bekkelaget and Holmlia on track segment 50, which
    // starts 0.36 of the way from Oslo S and ends past Holmlia. The second
    // train reaches it while the first stands at Holmlia for 3 minutes.
    let mut graph = RailwayGraph::new();
    let oslo = station(&mut graph, "Oslo S", false, &[None, None]);
    let bekkelaget = station(&mut graph, "Nedre Bekkelaget", false, &[None, None]);
    let holmlia = station(&mut graph, "Holmlia", false, &[None, None]);
    let rosenholm = station(&mut graph, "Rosenholm", false, &[None, None]);
    let first = graph.add_track(oslo, bekkelaget, double(), Some(4.0));
    let second = graph.add_track(bekkelaget, holmlia, double(), Some(2.0));
    let third = graph.add_track(holmlia, rosenholm, double(), Some(2.0));
    let l2 = uuid::Uuid::new_v4();
    let run = |name: &str, leave: NaiveDateTime, holmlia_stand_s: i64| {
        let seconds = chrono::Duration::seconds;
        let bekkelaget_arrive = leave + seconds(217);
        let holmlia_arrive = bekkelaget_arrive + seconds(130);
        let holmlia_leave = holmlia_arrive + seconds(holmlia_stand_s);
        journey(
            name,
            l2,
            true,
            &[
                (oslo, leave, leave),
                (bekkelaget, bekkelaget_arrive, bekkelaget_arrive + seconds(30)),
                (holmlia, holmlia_arrive, holmlia_leave),
                (rosenholm, holmlia_leave + seconds(60), holmlia_leave + seconds(60)),
            ],
            vec![leg(first, 0, 0, 0), leg(second, 0, 0, 0), leg(third, 0, 0, 0)],
        )
    };
    let journeys = vec![run("L2 0002", at(6, 43, 13), 180), run("L2 0004", at(6, 48, 10), 30)];
    let mut ctx = context(&graph);
    ctx.path_blocks.insert(
        l2,
        ResolvedPaths {
            segments: vec![
                path_segment(49, anchor_at(oslo, first, 0.0), anchor_at(oslo, first, 0.36)),
                path_segment(50, anchor_at(oslo, first, 0.36), anchor_at(holmlia, third, 0.5)),
            ],
            blocks: vec![path_signal("2470.1", anchor_at(oslo, first, 0.0), &[first], &[0])],
            stands: vec![
                ResolvedStand { forward: true, at: anchor_at(oslo, first, 1.0), segments: vec![1] },
                ResolvedStand { forward: true, at: anchor_at(bekkelaget, second, 1.0), segments: vec![1] },
            ],
        },
    );
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(of_type(&conflicts, ConflictType::PathBlocked).is_empty(), "{conflicts:#?}");
}

/// Uddevalla - Ljungskile - Svenshögen on single track, 10 km each side,
/// with a two-track loop at Ljungskile. Segment ids: 10 Uddevalla -
/// Ljungskile, 11 and 12 the loop tracks, 13 Ljungskile - Svenshögen.
struct Bohusbanan {
    graph: RailwayGraph,
    uddevalla: NodeIndex,
    ljungskile: NodeIndex,
    svenshogen: NodeIndex,
    south: EdgeIndex,
    north: EdgeIndex,
}

/// The loop track ids at Ljungskile.
const LOOP_TRACK_1: usize = 11;
const LOOP_TRACK_2: usize = 12;
/// 15 m past Ljungskile on its 10 km sections.
const PAST_LJUNGSKILE: f64 = 0.0015;

fn bohusbanan() -> Bohusbanan {
    let mut graph = RailwayGraph::new();
    let uddevalla = station(&mut graph, "Uddevalla", false, &[None, None]);
    let ljungskile = station(&mut graph, "Ljungskile", true, &[None, None]);
    let svenshogen = station(&mut graph, "Svenshögen", false, &[None, None]);
    let south = graph.add_track(uddevalla, ljungskile, single(), Some(10.0));
    let north = graph.add_track(ljungskile, svenshogen, single(), Some(10.0));
    Bohusbanan {
        graph,
        uddevalla,
        ljungskile,
        svenshogen,
        south,
        north,
    }
}

impl Bohusbanan {
    /// A northbound train from Uddevalla at `leave`, ten minutes to
    /// Ljungskile, standing there until `loop_leave`, ten minutes on.
    fn north(&self, name: &str, line: uuid::Uuid, leave: NaiveDateTime, loop_leave: NaiveDateTime) -> TrainJourney {
        let arrive = leave + chrono::Duration::minutes(10);
        let end = loop_leave + chrono::Duration::minutes(10);
        journey(
            name,
            line,
            true,
            &[
                (self.uddevalla, leave, leave),
                (self.ljungskile, arrive, loop_leave),
                (self.svenshogen, end, end),
            ],
            vec![leg(self.south, 0, 0, 1), leg(self.north, 0, 1, 0)],
        )
    }

    /// A southbound train from Svenshögen at `leave`, ten minutes to
    /// Ljungskile, standing there until `loop_leave`, ten minutes on.
    fn south(&self, name: &str, line: uuid::Uuid, leave: NaiveDateTime, loop_leave: NaiveDateTime) -> TrainJourney {
        let arrive = leave + chrono::Duration::minutes(10);
        let end = loop_leave + chrono::Duration::minutes(10);
        journey(
            name,
            line,
            true,
            &[
                (self.svenshogen, leave, leave),
                (self.ljungskile, arrive, loop_leave),
                (self.uddevalla, end, end),
            ],
            vec![leg(self.north, 0, 0, 0), leg(self.south, 0, 0, 0)],
        )
    }

    /// Northbound: 8585.1 at Uddevalla reserves the single track and loop
    /// track 2 to 15 m past Ljungskile, 1799.3 there the rest.
    fn northbound(&self) -> ResolvedPaths {
        let (u, l) = (self.uddevalla, self.ljungskile);
        ResolvedPaths {
            segments: vec![
                path_segment(10, anchor_at(u, self.south, 0.0), anchor_at(u, self.south, 0.97)),
                path_segment(
                    LOOP_TRACK_2,
                    anchor_at(u, self.south, 0.97),
                    anchor_at(l, self.north, PAST_LJUNGSKILE),
                ),
                path_segment(13, anchor_at(l, self.north, PAST_LJUNGSKILE), anchor_at(l, self.north, 1.0)),
            ],
            blocks: vec![
                path_signal("8585.1", anchor_at(u, self.south, 0.0), &[self.south, self.north], &[0, 1]),
                path_signal("1799.3", anchor_at(l, self.north, 0.0), &[self.north], &[2]),
            ],
            stands: Vec::new(),
        }
    }

    /// Southbound on loop track `loop_track`: 1802.2 at Svenshögen reserves
    /// the single track and the loop track, 1795.1 at Ljungskile the rest.
    fn southbound(&self, loop_track: usize) -> ResolvedPaths {
        let (s, l) = (self.svenshogen, self.ljungskile);
        ResolvedPaths {
            segments: vec![
                path_segment(13, anchor_at(s, self.north, 0.0), anchor_at(s, self.north, 0.97)),
                path_segment(loop_track, anchor_at(s, self.north, 0.97), anchor_at(l, self.south, 0.03)),
                path_segment(10, anchor_at(l, self.south, 0.03), anchor_at(l, self.south, 1.0)),
            ],
            blocks: vec![
                path_signal("1802.2", anchor_at(s, self.north, 0.0), &[self.north, self.south], &[0, 1]),
                path_signal("1795.1", anchor_at(l, self.south, 0.0), &[self.south], &[2]),
            ],
            stands: Vec::new(),
        }
    }
}

#[test]
fn trains_on_different_loop_tracks_do_not_hold_each_other() {
    // VT3 0009 passes 8585.1 at 06:40:53 and stands on loop track 2 until
    // 06:52:39; VT3 0002 passes 1802.2 at 06:41 for loop track 1 and the
    // single track 0009 enters only at 06:52:39.
    let net = bohusbanan();
    let (north, south) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.north("VT3 0009", north, at(6, 40, 53), at(6, 52, 39)),
        net.south("VT3 0002", south, at(6, 41, 0), at(6, 54, 0)),
    ];
    let mut ctx = context(&net.graph);
    ctx.path_blocks.insert(north, net.northbound());
    ctx.path_blocks.insert(south, net.southbound(LOOP_TRACK_1));
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(of_type(&conflicts, ConflictType::PathBlocked).is_empty(), "{conflicts:#?}");

    // Without 1799.3 the single track past 8585.1's block is still held
    // only from entering it.
    if let Some(paths) = ctx.path_blocks.get_mut(&north) {
        paths.blocks.truncate(1);
    }
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(of_type(&conflicts, ConflictType::PathBlocked).is_empty(), "{conflicts:#?}");
}

#[test]
fn a_train_holds_the_segments_of_its_block_from_its_signal() {
    // 0009 reserves loop track 2 at 06:40:53 and enters it at 06:49:42;
    // 0004, booked on loop track 2 too, reaches 1802.2 at 06:45 and waits
    // until 0009 has left the single track beyond at 07:02:39.
    let net = bohusbanan();
    let (north, south) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.north("VT3 0009", north, at(6, 40, 53), at(6, 52, 39)),
        net.south("VT3 0004", south, at(6, 45, 0), at(6, 56, 0)),
    ];
    let mut ctx = context(&net.graph);
    ctx.path_blocks.insert(north, net.northbound());
    ctx.path_blocks.insert(south, net.southbound(LOOP_TRACK_2));
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    let waits = waits_of(&conflicts, "VT3 0004");
    assert_eq!(waits.len(), 1, "{conflicts:#?}");
    assert_eq!(waits[0].journey2_id, "VT3 0009");
    assert_eq!(waits[0].overlap_s, 1059);
}

#[test]
fn a_segment_where_two_blocks_meet_is_held_from_the_signal_before_its_middle() {
    // F6 passes 8553.1 at 12:31, whose block ends at 3752.2, standing 80 m
    // into segment 3. F6 passes 3752.2 at 12:41:05, so it holds segment 3
    // from entering it at 12:40, after the train starting at Bryn has
    // reserved it at 12:38.
    let net = romeriksporten();
    let (f6, l2) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let journeys = vec![
        net.west("F6 2130", f6, at(12, 30, 0), 60),
        journey(
            "L2 2238",
            l2,
            true,
            &[
                (net.bryn, at(12, 38, 0), at(12, 38, 0)),
                (net.oslo, at(12, 42, 0), at(12, 42, 0)),
            ],
            vec![leg(net.city, 0, 0, 0)],
        ),
    ];
    let mut ctx = net.context(&[f6, l2], &[]);
    let city_signal = anchor_at(net.bryn, net.city, 0.02);
    if let Some(paths) = ctx.path_blocks.get_mut(&f6) {
        paths.blocks = vec![
            path_signal(
                "8553.1",
                anchor_at(net.lillestrom, net.tunnel, 0.1),
                &[net.tunnel, net.city],
                &[0, 1, 2],
            ),
            path_signal("3752.2", city_signal, &[net.city], &[2, 3]),
        ];
    }
    if let Some(paths) = ctx.path_blocks.get_mut(&l2) {
        paths.blocks = vec![path_signal(
            "3752.4",
            anchor_at(net.bryn, net.city, 0.0),
            &[net.city],
            &[2],
        )];
    }
    let (conflicts, _) = detect_line_conflicts(&journeys, &ctx);
    assert!(waits_of(&conflicts, "L2 2238").is_empty(), "{conflicts:#?}");
}

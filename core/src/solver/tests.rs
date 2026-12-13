//! Solver tests on small hand-built networks.

use chrono::Duration;
use petgraph::stable_graph::{EdgeIndex, NodeIndex};

use super::*;
use crate::constants::{BASE_DATE, BASE_MIDNIGHT};
use crate::models::{
    Junction, Junctions, Line, Platform, RouteSegment, Stations, Track, TrackDirection,
    TrackHandedness, Tracks,
};
use crate::ops::{self, ApplyCtx, IdGenerations, LineOp, ObjectId, Op, RouteDirection};

/// Minutes each train needs on one section of the fixtures.
const RUN_MIN: i64 = 5;
const TIME_LIMIT_S: f64 = 20.0;

/// Bergen - Arna - Voss, single track, with a two-platform station at Arna.
struct Network {
    project: Project,
    bergen_arna: EdgeIndex,
    arna_voss: EdgeIndex,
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

fn set_platforms(project: &mut Project, node: NodeIndex, count: usize) {
    let station = project.graph.graph[node].as_station_mut().expect("station");
    station.platforms = (1..=count)
        .map(|n| Platform {
            name: n.to_string(),
            length_m: None,
            arrive_from: Vec::new(),
        })
        .collect();
}

fn single_track_network() -> Network {
    let mut project = Project::empty();
    let graph = &mut project.graph;
    let bergen = graph.add_or_get_station("Bergen".to_string());
    let arna = graph.add_or_get_station("Arna".to_string());
    let voss = graph.add_or_get_station("Voss".to_string());
    let bergen_arna = graph.add_track(bergen, arna, single(), Some(8.0));
    let arna_voss = graph.add_track(arna, voss, single(), Some(60.0));
    Network {
        project,
        bergen_arna,
        arna_voss,
    }
}

fn segment(edge: EdgeIndex, platform: usize, minutes: i64, wait_s: i64) -> RouteSegment {
    RouteSegment {
        edge_index: edge.index(),
        track_index: 0,
        origin_platform: platform,
        destination_platform: platform,
        duration: Some(Duration::minutes(minutes)),
        wait_time: Duration::seconds(wait_s),
        external_stop_idx: None,
        alternative_platforms: crate::models::AlternativePlatforms::default(),
    }
}

fn at(hour: u32, minute: u32) -> chrono::NaiveDateTime {
    BASE_DATE.and_hms_opt(hour, minute, 0).expect("time")
}

/// A line Bergen - Voss and back every `headway_min`, forward trains on
/// platform 1 and return trains on platform 2, both from 06:00.
fn shuttle(net: &Network, name: &str, headway_min: i64) -> Line {
    let mut line = Line::create_from_ids(&[name.to_string()], 0).remove(0);
    line.sync_routes = false;
    line.frequency = Duration::minutes(headway_min);
    line.forward_route = vec![
        segment(net.bergen_arna, 0, RUN_MIN, 60),
        segment(net.arna_voss, 0, RUN_MIN, 30),
    ];
    line.return_route = vec![
        segment(net.arna_voss, 1, RUN_MIN, 60),
        segment(net.bergen_arna, 1, RUN_MIN, 30),
    ];
    line.first_departure = at(6, 0);
    line.return_first_departure = at(6, 0);
    line.last_departure = at(20, 0);
    line.return_last_departure = at(20, 0);
    line
}

/// Three lines every hour on one single-track route, all leaving at 06:00.
fn three_lines() -> Network {
    let mut net = single_track_network();
    let lines: Vec<Line> = ["R10", "R11", "R12"]
        .iter()
        .map(|name| shuttle(&net, name, 60))
        .collect();
    net.project.lines = lines;
    net
}

fn line_ids(project: &Project) -> Vec<uuid::Uuid> {
    project.lines.iter().map(|line| line.id).collect()
}

fn request(line_ids: Vec<uuid::Uuid>) -> SolveRequest {
    SolveRequest {
        line_ids,
        time_limit_s: Some(TIME_LIMIT_S),
        ..SolveRequest::default()
    }
}

fn applied(project: &Project, proposal_ops: &[Op]) -> Project {
    let mut project = project.clone();
    let generations = IdGenerations::default();
    let ctx = ApplyCtx {
        generations: &generations,
        files: None,
    };
    for op in proposal_ops {
        ops::apply(&mut project, op, &ctx).expect("proposed op applies");
    }
    project
}

fn line_op(op: &Op) -> &LineOp {
    match op {
        Op::Line(op) => op,
        other => panic!("not a line op: {other:?}"),
    }
}

#[test]
fn a_known_timetable_of_the_three_line_fixture_has_no_conflicts() {
    let net = three_lines();
    let ids = line_ids(&net.project);
    assert!(!pattern_conflicts(&net.project, &ids).is_empty());
    // Lines 20 minutes apart; return trains leave a second after the forward
    // train and cross it at Arna, where the forward train waits 2 s longer.
    let known: Vec<Op> = net
        .project
        .lines
        .iter()
        .zip([0_i64, 20, 40])
        .flat_map(|(line, minutes)| {
            let id = ObjectId::Line(line.id);
            let shift = |direction, delta_s| LineOp::ShiftLine {
                line: id,
                direction: Some(direction),
                delta_s,
            };
            [
                shift(RouteDirection::Forward, minutes * 60),
                shift(RouteDirection::Return, minutes * 60 + 1),
                LineOp::SetWaitTime {
                    line: id,
                    direction: RouteDirection::Forward,
                    stop: 1,
                    wait_s: 62,
                },
            ]
        })
        .map(Op::Line)
        .collect();
    let conflicts = pattern_conflicts(&applied(&net.project, &known), &ids);
    assert!(conflicts.is_empty(), "known timetable: {conflicts:?}");
}

#[test]
fn the_three_line_fixture_solves_without_conflicts() {
    let net = three_lines();
    let ids = line_ids(&net.project);
    let proposal = solve(&net.project, &request(ids.clone())).expect("solve");
    assert_eq!(proposal.status, SolveStatus::Optimal, "{proposal:?}");
    assert!(proposal.unresolved.is_empty());
    assert_eq!(proposal.period_s, 3600);
    assert!(proposal.current_slack_s > 0.0);
    assert!(proposal.slack_s < 0.5);
    // The known timetable shifts two lines by 20 and 40 minutes and adds 6 s
    // of dwell; the optimum costs no more.
    let known_cost = 0.1 * f64::from(2 * 1200 + 2 * 1201 + 2 * 2400 + 2 * 2401) / 2.0 + 6.0;
    assert!(
        proposal.objective <= known_cost,
        "objective {}",
        proposal.objective
    );
    assert!(proposal
        .ops
        .iter()
        .any(|op| matches!(line_op(op), LineOp::ShiftLine { .. })));

    let solved = applied(&net.project, &proposal.ops);
    let conflicts = pattern_conflicts(&solved, &ids);
    assert!(conflicts.is_empty(), "after the proposal: {conflicts:?}");
}

#[test]
fn proposed_ops_serialize_in_the_apply_ops_shape() {
    let net = three_lines();
    let proposal = solve(&net.project, &request(line_ids(&net.project))).expect("solve");
    let json = serde_json::to_value(&proposal.ops).expect("ops as json");
    let shift = json
        .as_array()
        .and_then(|ops| ops.iter().find(|op| op["op"] == "ShiftLine"))
        .expect("a shift");
    assert_eq!(shift["group"], "line");
    assert!(shift["line"]
        .as_str()
        .is_some_and(|id| id.starts_with("line:")));
    assert!(shift["direction"] == "forward" || shift["direction"] == "return");
    let back: Vec<Op> = serde_json::from_value(json).expect("ops parse back");
    assert_eq!(back, proposal.ops);
}

#[test]
fn a_line_too_frequent_for_its_single_track_reports_the_sections() {
    let mut net = single_track_network();
    // Five minutes a section, every four minutes, both ways on single track.
    let mut line = shuttle(&net, "R20", 60);
    line.frequency = Duration::minutes(4);
    let id = line.id;
    net.project.lines = vec![line];
    let proposal = solve(&net.project, &request(vec![id])).expect("solve");
    assert_eq!(proposal.status, SolveStatus::Infeasible, "{proposal:?}");
    assert!(proposal.slack_s > 0.0);
    assert!(!proposal.unresolved.is_empty());
    for broken in &proposal.unresolved {
        assert_eq!(broken.rule, RuleKind::SingleTrack, "{broken:?}");
        assert!(
            [
                Place::Section(net.bergen_arna.index()),
                Place::Section(net.arna_voss.index())
            ]
            .contains(&broken.place),
            "{broken:?}"
        );
        assert_eq!((broken.line1, broken.line2), (id, id));
        assert!(broken.slack_s > 0.5);
    }
    for section in [net.bergen_arna, net.arna_voss] {
        assert!(proposal
            .unresolved
            .iter()
            .any(|b| b.place == Place::Section(section.index())));
    }
}

/// Bergen (one platform) - Arna - Voss on double track, ten minutes each
/// way without a stop at Arna, with trains turning on their platform at
/// both ends.
fn turning_line(headway_min: i64, return_first: chrono::NaiveDateTime) -> (Project, uuid::Uuid) {
    let mut project = Project::empty();
    let bergen = project.graph.add_or_get_station("Bergen".to_string());
    let arna = project.graph.add_or_get_station("Arna".to_string());
    let voss = project.graph.add_or_get_station("Voss".to_string());
    set_platforms(&mut project, bergen, 1);
    let bergen_arna = project.graph.add_track(bergen, arna, double(), Some(8.0));
    let arna_voss = project.graph.add_track(arna, voss, double(), Some(60.0));
    let mut line = Line::create_from_ids(&["R30".to_string()], 0).remove(0);
    line.sync_routes = false;
    line.frequency = Duration::minutes(headway_min);
    let leg = |edge, track| RouteSegment {
        track_index: track,
        ..segment(edge, 0, RUN_MIN, 0)
    };
    line.forward_route = vec![leg(bergen_arna, 0), leg(arna_voss, 0)];
    line.return_route = vec![leg(arna_voss, 1), leg(bergen_arna, 1)];
    line.first_departure = at(6, 0);
    line.return_first_departure = return_first;
    line.last_departure = at(20, 0);
    line.return_last_departure = at(20, 0);
    line.forward_turnaround = true;
    line.return_turnaround = true;
    line.min_turnaround_s = Some(300);
    let id = line.id;
    project.lines = vec![line];
    (project, id)
}

/// Seconds from each direction's arrival to the next departure the other
/// way at the same terminus, with the solved line.
fn layovers(line: &Line) -> (i64, i64) {
    let headway = line.frequency.num_seconds();
    let run = 600;
    let forward =
        (line.first_departure - BASE_MIDNIGHT).num_seconds();
    let back = (line.return_first_departure - BASE_DATE.and_hms_opt(0, 0, 0).expect("midnight"))
        .num_seconds();
    (
        (back - forward - run).rem_euclid(headway),
        (forward - back - run).rem_euclid(headway),
    )
}

#[test]
fn trains_turn_in_at_least_the_minimum_turnaround() {
    // Return trains leave Voss two minutes after the forward train arrives.
    let (project, id) = turning_line(20, at(6, 12));
    let before = &project.lines[0];
    assert_eq!(layovers(before).0, 120);
    let proposal = solve(&project, &request(vec![id])).expect("solve");
    assert_eq!(proposal.status, SolveStatus::Optimal, "{proposal:?}");
    let solved = applied(&project, &proposal.ops);
    let (at_voss, at_bergen) = layovers(&solved.lines[0]);
    assert!(at_voss >= 300, "layover at Voss {at_voss}");
    assert!(at_bergen >= 300, "layover at Bergen {at_bergen}");
    let fleet = &proposal.fleet[0];
    assert_eq!(
        fleet
            .layovers_s
            .iter()
            .copied()
            .collect::<std::collections::BTreeSet<_>>(),
        [at_voss, at_bergen].into_iter().collect()
    );
    assert_eq!(fleet.cycle_s, 1200 + at_voss + at_bergen);
    assert_eq!(fleet.fleet, 2);
    assert!(fleet.closed);
    let conflicts = pattern_conflicts(&solved, &[id]);
    assert!(conflicts.is_empty(), "after the proposal: {conflicts:?}");
}

/// The fleet of the turning line on a ten-minute headway, held as it is.
fn fixed_fleet(min_turnaround_s: i64) -> FleetNeed {
    let (mut project, id) = turning_line(10, at(6, 15));
    project.lines[0].min_turnaround_s = Some(min_turnaround_s);
    project.lines[0].forward_turnaround = false;
    project.lines[0].return_turnaround = false;
    project.lines[0].fleet_in_save = Some(4);
    let held = SolveRequest {
        offset_bounds: OffsetBounds {
            max_shift_s: Some(0),
        },
        dwell_bounds: DwellBounds {
            max_extra_s: Some(0),
        },
        supplement_bounds: SupplementBounds {
            max_percent: Some(0.0),
        },
        ..request(vec![id])
    };
    let proposal = solve(&project, &held).expect("solve");
    assert!(proposal.ops.is_empty(), "{proposal:?}");
    proposal.fleet[0].clone()
}

#[test]
fn the_fleet_covers_the_cycle_with_its_layovers() {
    // 10 min each way and 5 min at each end: 30 min, three trains.
    let fleet = fixed_fleet(300);
    assert_eq!(fleet.headway_s, 600);
    assert_eq!(fleet.layovers_s, vec![300, 300]);
    assert_eq!(fleet.cycle_s, 1800);
    assert_eq!(fleet.fleet, 3);
    assert_eq!(fleet.fleet_in_save, Some(4));
    // A 6 min turnaround misses the next departure at each end.
    let fleet = fixed_fleet(360);
    assert_eq!(fleet.layovers_s, vec![900, 900]);
    assert_eq!(fleet.cycle_s, 3000);
    assert_eq!(fleet.fleet, 5);
}

#[test]
fn requests_are_checked() {
    let net = three_lines();
    let mut manual = net.project.clone();
    manual.lines[0].schedule_mode = crate::models::ScheduleMode::Manual;
    let id = manual.lines[0].id;
    assert!(matches!(
        solve(&manual, &request(vec![id])),
        Err(SolveError::InvalidRequest(_))
    ));
    let unknown = request(vec![uuid::Uuid::new_v4()]);
    assert!(matches!(
        solve(&net.project, &unknown),
        Err(SolveError::InvalidRequest(_))
    ));
    let odd_period = SolveRequest {
        period_s: Some(1000),
        ..request(line_ids(&net.project))
    };
    assert!(matches!(
        solve(&net.project, &odd_period),
        Err(SolveError::InvalidRequest(_))
    ));
    let all_fixed = SolveRequest {
        fixed_lines: line_ids(&net.project),
        ..SolveRequest::default()
    };
    assert!(matches!(
        solve(&net.project, &all_fixed),
        Err(SolveError::InvalidRequest(_))
    ));
}

#[test]
fn fixed_lines_keep_their_times_and_constrain_the_others() {
    let net = three_lines();
    let ids = line_ids(&net.project);
    let fixed = vec![ids[0], ids[1]];
    let mut project = net.project.clone();
    project.lines[1].first_departure = at(6, 20);
    project.lines[1].return_first_departure = at(6, 20);
    let proposal = solve(
        &project,
        &SolveRequest {
            fixed_lines: fixed.clone(),
            ..request(vec![ids[2]])
        },
    )
    .expect("solve");
    assert_eq!(proposal.status, SolveStatus::Optimal, "{proposal:?}");
    for op in &proposal.ops {
        match line_op(op) {
            LineOp::ShiftLine { line, .. }
            | LineOp::SetWaitTime { line, .. }
            | LineOp::SetSegmentDuration { line, .. } => {
                assert_eq!(*line, ObjectId::Line(ids[2]));
            }
            other => panic!("unexpected op {other:?}"),
        }
    }
    let solved = applied(&project, &proposal.ops);
    assert!(pattern_conflicts(&solved, &ids).is_empty());
}

/// Bergen - Arna - Voss - Myrdal: a stop at Arna, then one duration over
/// Voss to Myrdal, with the return route kept in sync.
fn synced_line() -> (Project, uuid::Uuid) {
    let mut project = Project::empty();
    let graph = &mut project.graph;
    let names = ["Bergen", "Arna", "Voss", "Myrdal"];
    let nodes: Vec<NodeIndex> = names.iter().map(|n| graph.add_or_get_station((*n).to_string())).collect();
    let edges: Vec<EdgeIndex> = nodes.windows(2).map(|w| graph.add_track(w[0], w[1], double(), Some(10.0))).collect();
    let mut line = Line::create_from_ids(&["R40".to_string()], 0).remove(0);
    line.frequency = Duration::minutes(30);
    line.forward_route = vec![
        segment(edges[0], 0, 10, 60),
        segment(edges[1], 0, 12, 0),
        RouteSegment {
            duration: None,
            ..segment(edges[2], 0, 0, 30)
        },
    ];
    line.apply_route_sync_if_enabled();
    let id = line.id;
    project.lines = vec![line];
    (project, id)
}

#[test]
fn the_model_predicts_the_times_the_proposed_ops_give() {
    let (project, id) = synced_line();
    let limits = Limits::resolve(&project, &request(vec![id])).expect("limits");
    let mut program = expr::Program::default();
    let patterns = pattern::build(&project, &limits, &mut program).expect("patterns");
    assert!(patterns
        .decisions
        .iter()
        .any(|d| matches!(d.decision, pattern::Decision::Supplement { .. })));
    let mut values = program.initial_values();
    for (n, decision) in patterns.decisions.iter().enumerate() {
        let spec = &program.vars[decision.var];
        let wanted = 7.0 + 13.0 * f64::from(u8::try_from(n).expect("few decisions"));
        values[decision.var] = wanted.clamp(spec.lower, spec.upper.unwrap_or(wanted));
    }
    // Each equality defines one event time from earlier variables.
    for equality in &program.equalities {
        let (event, coefficient) = equality.terms[0];
        let mut rest = equality.clone();
        rest.terms.remove(0);
        values[event] = -rest.eval(&values) / coefficient;
    }
    let solved = applied(&project, &proposal::ops(&patterns, &values));
    let actual = pattern::reference_times(&solved.lines[0], &solved.graph);
    for pattern in &patterns.list {
        let slot = usize::from(!pattern.forward());
        let times = actual[slot].as_ref().expect("reference train");
        for (i, &(arrival, departure)) in times.iter().enumerate() {
            assert!((pattern.arrivals[i].eval(&values) - arrival).abs() < 1e-6, "{:?} arrival {i}", pattern.direction);
            assert!((pattern.departures[i].eval(&values) - departure).abs() < 1e-6, "{:?} departure {i}", pattern.direction);
        }
    }
}

/// Voss west of a flat junction, Myrdal north-east and Flåm south-east of
/// it, on double track. One line runs Voss to Flåm and one Myrdal to Voss,
/// both passing the junction at 06:05 every hour, on the tracks for
/// right-hand running.
fn opposing_through_a_laid_out_fork(handedness: TrackHandedness) -> Project {
    let mut project = Project::empty();
    project.settings.track_handedness = handedness;
    let graph = &mut project.graph;
    let voss = graph.add_or_get_station("Voss".to_string());
    let fork = graph.add_junction(Junction {
        name: Some("Voss junction".to_string()),
        position: None,
        routing_rules: Vec::new(),
        label_position: None,
        external_id: None,
        grade_separated: false,
    });
    let myrdal = graph.add_or_get_station("Myrdal".to_string());
    let flam = graph.add_or_get_station("Flåm".to_string());
    for (node, position) in [
        (voss, (0.0, 0.0)),
        (fork, (100.0, 0.0)),
        (myrdal, (200.0, -50.0)),
        (flam, (200.0, 50.0)),
    ] {
        graph.set_station_position(node, position);
    }
    let trunk = graph.add_track(voss, fork, double(), Some(5.0));
    let to_myrdal = graph.add_track(fork, myrdal, double(), Some(5.0));
    let to_flam = graph.add_track(fork, flam, double(), Some(5.0));
    let on_track = |edge, track_index| RouteSegment {
        track_index,
        ..segment(edge, 0, RUN_MIN, 0)
    };
    let one_way = |name: &str, route: Vec<RouteSegment>| {
        let mut line = Line::create_from_ids(&[name.to_string()], 0).remove(0);
        line.sync_routes = false;
        line.frequency = Duration::minutes(60);
        line.forward_route = route;
        line.return_route = Vec::new();
        line.first_departure = at(6, 0);
        line.last_departure = at(20, 0);
        line
    };
    project.lines = vec![
        one_way("FLM", vec![on_track(trunk, 0), on_track(to_flam, 0)]),
        one_way("R41", vec![on_track(to_myrdal, 1), on_track(trunk, 1)]),
    ];
    project
}

/// Junction spacings the solver model builds between the project's lines.
fn junction_spacings(project: &Project) -> usize {
    let limits = Limits::resolve(project, &request(line_ids(project))).expect("limits");
    let mut program = expr::Program::default();
    let patterns = pattern::build(project, &limits, &mut program).expect("patterns");
    rules::build(project, &patterns, &mut program)
        .iter()
        .filter(|spacing| spacing.kind == RuleKind::Junction)
        .count()
}

fn junction_conflicts(project: &Project) -> usize {
    pattern_conflicts(project, &line_ids(project))
        .iter()
        .filter(|c| c.conflict_type == crate::conflict::ConflictType::Junction)
        .count()
}

#[test]
fn the_junction_rule_separates_only_movements_the_checker_says_cross() {
    // Right-hand running: the train to Flåm keeps right of the one from
    // Myrdal, so the checker accepts them together and the model leaves
    // them be.
    let right = opposing_through_a_laid_out_fork(TrackHandedness::RightHand);
    assert_eq!(junction_conflicts(&right), 0);
    assert_eq!(junction_spacings(&right), 0);

    // Left-hand running on the same tracks: their paths cross.
    let left = opposing_through_a_laid_out_fork(TrackHandedness::LeftHand);
    assert!(junction_conflicts(&left) > 0);
    assert_eq!(junction_spacings(&left), 1);
}

/// R40 and R41 both run Bergen - Arna on double track and end at Arna
/// platform 1, which has `alternatives` beside it.
fn two_lines_ending_on_one_platform(alternatives: &[usize]) -> (Project, NodeIndex) {
    let mut project = Project::empty();
    let graph = &mut project.graph;
    let bergen = graph.add_or_get_station("Bergen".to_string());
    let arna = graph.add_or_get_station("Arna".to_string());
    let edge = graph.add_track(bergen, arna, double(), Some(8.0));
    set_platforms(&mut project, bergen, 2);
    set_platforms(&mut project, arna, 2);
    project.lines = ["R40", "R41"]
        .iter()
        .enumerate()
        .map(|(i, name)| {
            let mut line = Line::create_from_ids(&[(*name).to_string()], 0).remove(0);
            line.sync_routes = false;
            line.frequency = Duration::minutes(60);
            line.forward_route = vec![RouteSegment {
                origin_platform: i,
                alternative_platforms: crate::models::AlternativePlatforms {
                    origin: Vec::new(),
                    destination: alternatives.to_vec(),
                },
                ..segment(edge, 0, RUN_MIN, 0)
            }];
            line.return_route = Vec::new();
            line.first_departure = at(6, 0);
            line.last_departure = at(20, 0);
            line
        })
        .collect();
    (project, arna)
}

#[test]
fn a_stop_with_alternative_platforms_is_not_held_to_its_platform() {
    let platform_spacings_at = |(project, node): (Project, NodeIndex)| {
        let limits = Limits::resolve(&project, &request(line_ids(&project))).expect("limits");
        let mut program = expr::Program::default();
        let patterns = pattern::build(&project, &limits, &mut program).expect("patterns");
        rules::build(&project, &patterns, &mut program)
            .iter()
            .filter(|spacing| spacing.place == rules::Place::Node(node.index()))
            .filter(|spacing| matches!(spacing.kind, RuleKind::Platform | RuleKind::Turnaround))
            .count()
    };
    assert!(platform_spacings_at(two_lines_ending_on_one_platform(&[])) > 0);
    assert_eq!(platform_spacings_at(two_lines_ending_on_one_platform(&[1])), 0);
}

#[test]
fn the_solver_context_carries_train_lengths_with_platform_length_checks_off() {
    let mut project = single_track_network().project;
    project.settings.check_platform_length = false;
    let mut lines = Line::create_from_ids(&["R40".to_string()], 0);
    lines[0].train_length_m = Some(214.6);
    let (context, _) = check::conflict_context(&project, &lines);
    assert_eq!(context.train_lengths_m.get(&lines[0].id), Some(&214.6));
    assert!(!context.check_platform_length);
}

use chrono::{Duration, NaiveDateTime};
use criterion::{black_box, criterion_group, criterion_main, Criterion};
use nimby_graph::constants::BASE_MIDNIGHT;
use nimby_graph::train_journey::{JourneySegment, TrainJourney};
use nimby_graph::conflict::{detect_line_conflicts, SerializableConflictContext};
use nimby_graph::import::csv::{analyze_csv, parse_csv_with_mapping};
use nimby_graph::models::{
    BlockBoundary, BlockDirection, Junction, Junctions, Node, Platform, RailwayGraph, Stations,
    Track, TrackDirection, TrackHandedness, Tracks,
};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};

/// First departure of every line in the rule fixture, in seconds after
/// midnight (05:00).
const RULES_FIRST_DEPARTURE_S: i64 = 5 * 3600;
/// Last departure of every line in the rule fixture (23:00).
const RULES_LAST_DEPARTURE_S: i64 = 23 * 3600;
/// Interval of the double-track branch lines (10 min).
const BRANCH_A_INTERVAL_S: i64 = 600;
/// Interval of the single-track branch lines (20 min).
const BRANCH_B_INTERVAL_S: i64 = 1200;
/// Train lengths of the two branches' lines, in metres.
const BRANCH_A_TRAIN_M: f64 = 200.0;
const BRANCH_B_TRAIN_M: f64 = 160.0;
const RULES_MARGIN_S: i64 = 30;
const RULES_HEADWAY_S: i64 = 120;
const RULES_JUNCTION_CLEARANCE_S: i64 = 60;
const MINUTE_S: i64 = 60;

fn benchmark_conflict_detection(c: &mut Criterion) {
    // Load test data from R70.csv
    let csv_content = std::fs::read_to_string("test-data/R70.csv")
        .expect("Failed to read test-data/R70.csv");

    let config = analyze_csv(&csv_content, None).expect("Failed to analyze CSV");
    let mut graph = RailwayGraph::new();
    let lines = parse_csv_with_mapping(&csv_content, &config, &mut graph, 0, nimby_graph::models::TrackHandedness::RightHand);

    let journeys = TrainJourney::generate_journeys(&lines, &graph, None);
    let journeys_vec: Vec<_> = journeys.values().cloned().collect();

    // Build serializable context
    let station_indices = graph.graph.node_indices()
        .enumerate()
        .map(|(idx, node_idx)| (node_idx, idx))
        .collect();
    let context = SerializableConflictContext::from_graph(
        &graph,
        station_indices,
        chrono::Duration::seconds(30),
        chrono::Duration::seconds(30),
        false,
    );

    // Benchmark journey generation
    c.bench_function("generate_journeys", |b| {
        b.iter(|| {
            TrainJourney::generate_journeys(black_box(&lines), black_box(&graph), None)
        });
    });

    // Benchmark conflict detection
    c.bench_function("conflict_detection", |b| {
        b.iter(|| {
            detect_line_conflicts(
                black_box(&journeys_vec),
                black_box(&context),
            )
        });
    });

    // Benchmark the full pipeline (what happens on every change)
    c.bench_function("full_pipeline", |b| {
        b.iter(|| {
            let journeys = TrainJourney::generate_journeys(black_box(&lines), black_box(&graph), None);
            let journeys_vec: Vec<_> = journeys.values().cloned().collect();

            let station_indices = graph.graph.node_indices()
                .enumerate()
                .map(|(idx, node_idx)| (node_idx, idx))
                .collect();
            let context = SerializableConflictContext::from_graph(
                &graph,
                station_indices,
                chrono::Duration::seconds(30),
                chrono::Duration::seconds(30),
                false,
            );

            detect_line_conflicts(
                black_box(&journeys_vec),
                black_box(&context),
            )
        });
    });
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

/// A station with platforms of `lengths_m` at `position`.
fn station(
    graph: &mut RailwayGraph,
    name: &str,
    passing_loop: bool,
    lengths_m: &[f64],
    position: (f64, f64),
) -> NodeIndex {
    let node = graph.add_or_get_station(name.to_string());
    graph.set_station_position(node, position);
    let station = graph
        .graph
        .node_weight_mut(node)
        .and_then(Node::as_station_mut)
        .expect("station");
    station.passing_loop = passing_loop;
    station.platforms = lengths_m
        .iter()
        .enumerate()
        .map(|(i, &length_m)| Platform {
            name: (i + 1).to_string(),
            length_m: Some(length_m),
            arrive_from: Vec::new(),
        })
        .collect();
    node
}

/// Block signals on both tracks of a double-track edge at `at_km`.
fn signals(graph: &mut RailwayGraph, edge: EdgeIndex, at_km: &[f64]) {
    let segment = graph.graph.edge_weight_mut(edge).expect("edge");
    segment.blocks = at_km
        .iter()
        .flat_map(|&km| {
            [(0, BlockDirection::Forward), (1, BlockDirection::Backward)].map(
                |(track, direction)| BlockBoundary {
                    at_km: km,
                    track,
                    direction,
                    signal_id: None,
                },
            )
        })
        .collect();
}

/// One stopping pattern: nodes with arrival and departure offsets in
/// minutes, and the legs between them as (edge, track, origin platform,
/// destination platform).
struct Pattern {
    line: uuid::Uuid,
    name: &'static str,
    forward: bool,
    stops: Vec<(NodeIndex, i64, i64)>,
    legs: Vec<(EdgeIndex, usize, usize, usize)>,
    first_s: i64,
    interval_s: i64,
}

impl Pattern {
    fn journeys(&self) -> impl Iterator<Item = TrainJourney> + '_ {
        let count = (RULES_LAST_DEPARTURE_S - self.first_s) / self.interval_s + 1;
        (0..count).map(move |run| {
            let start = BASE_MIDNIGHT + Duration::seconds(self.first_s + run * self.interval_s);
            let time =
                |minutes: i64| -> NaiveDateTime { start + Duration::seconds(minutes * MINUTE_S) };
            let station_times: Vec<_> = self
                .stops
                .iter()
                .map(|&(node, arrival, departure)| (node, time(arrival), time(departure)))
                .collect();
            TrainJourney {
                id: uuid::Uuid::new_v4(),
                line_id: self.line,
                train_number: format!("{} {run}", self.name),
                departure_time: start,
                route_start_node: station_times.first().map(|stop| stop.0),
                route_end_node: station_times.last().map(|stop| stop.0),
                timing_inherited: vec![false; station_times.len()],
                station_times,
                segments: self
                    .legs
                    .iter()
                    .map(|&(edge, track, origin, destination)| JourneySegment {
                        edge_index: edge.index(),
                        track_index: track,
                        origin_platform: origin,
                        destination_platform: destination,
                        alternative_platforms: nimby_graph::models::AlternativePlatforms::default(),
                    })
                    .collect(),
                color: "#1F77B4".to_string(),
                thickness: 2.0,
                is_forward: self.forward,
            }
        })
    }
}

/// A trunk from Bergen to a flat junction, a double-track branch with block
/// signals to Arna and a single-track branch over two crossing loops and a
/// one-platform halt to Dale, laid out so the junction has sides. Lines run
/// both ways on each branch all day, so the run meets trains on single
/// track, follows them through blocks, crosses them at the junction and
/// stops trains at platforms shorter than they are.
fn rule_fixture() -> (Vec<TrainJourney>, SerializableConflictContext) {
    let mut graph = RailwayGraph::new();
    let bergen = station(&mut graph, "Bergen", false, &[220.0, 220.0], (0.0, 0.0));
    let junction = graph.add_junction(Junction {
        name: Some("Arna junction".to_string()),
        position: Some((100.0, 0.0)),
        routing_rules: Vec::new(),
        label_position: None,
        external_id: None,
        grade_separated: false,
    });
    let arna = station(&mut graph, "Arna", false, &[250.0, 150.0], (200.0, -60.0));
    let takvam = station(&mut graph, "Takvam", true, &[400.0, 400.0], (150.0, 50.0));
    let halt = station(&mut graph, "Trengereid", false, &[120.0], (200.0, 80.0));
    let stanghelle = station(
        &mut graph,
        "Stanghelle",
        true,
        &[400.0, 400.0],
        (250.0, 100.0),
    );
    let dale = station(&mut graph, "Dale", false, &[250.0, 250.0], (300.0, 110.0));
    let trunk = graph.add_track(bergen, junction, double(), Some(6.0));
    signals(&mut graph, trunk, &[2.0, 4.0]);
    let to_arna = graph.add_track(junction, arna, double(), Some(8.0));
    signals(&mut graph, to_arna, &[4.0]);
    let to_takvam = graph.add_track(junction, takvam, single(), Some(5.0));
    let to_halt = graph.add_track(takvam, halt, single(), Some(5.0));
    let to_stanghelle = graph.add_track(halt, stanghelle, single(), Some(5.0));
    let to_dale = graph.add_track(stanghelle, dale, single(), Some(5.0));

    let (line_a, line_b) = (uuid::Uuid::new_v4(), uuid::Uuid::new_v4());
    let patterns = [
        Pattern {
            line: line_a,
            name: "L1",
            forward: true,
            stops: vec![(bergen, 0, 0), (junction, 4, 4), (arna, 10, 10)],
            legs: vec![(trunk, 0, 0, 0), (to_arna, 0, 0, 1)],
            first_s: RULES_FIRST_DEPARTURE_S + 5 * MINUTE_S,
            interval_s: BRANCH_A_INTERVAL_S,
        },
        Pattern {
            line: line_a,
            name: "L1R",
            forward: false,
            stops: vec![(arna, 0, 0), (junction, 6, 6), (bergen, 10, 10)],
            legs: vec![(to_arna, 1, 0, 0), (trunk, 1, 0, 0)],
            first_s: RULES_FIRST_DEPARTURE_S + 5 * MINUTE_S,
            interval_s: BRANCH_A_INTERVAL_S,
        },
        Pattern {
            line: line_b,
            name: "R2",
            forward: true,
            stops: vec![
                (bergen, 0, 0),
                (junction, 4, 4),
                (takvam, 9, 10),
                (halt, 15, 16),
                (stanghelle, 21, 22),
                (dale, 27, 27),
            ],
            legs: vec![
                (trunk, 0, 1, 0),
                (to_takvam, 0, 0, 0),
                (to_halt, 0, 0, 0),
                (to_stanghelle, 0, 0, 0),
                (to_dale, 0, 0, 0),
            ],
            first_s: RULES_FIRST_DEPARTURE_S + 2 * MINUTE_S,
            interval_s: BRANCH_B_INTERVAL_S,
        },
        Pattern {
            line: line_b,
            name: "R2R",
            forward: false,
            stops: vec![
                (dale, 0, 0),
                (stanghelle, 5, 6),
                (halt, 11, 12),
                (takvam, 17, 18),
                (junction, 23, 23),
                (bergen, 27, 27),
            ],
            legs: vec![
                (to_dale, 0, 1, 1),
                (to_stanghelle, 0, 1, 0),
                (to_halt, 0, 0, 1),
                (to_takvam, 0, 1, 0),
                (trunk, 1, 0, 1),
            ],
            first_s: RULES_FIRST_DEPARTURE_S + 6 * MINUTE_S,
            interval_s: BRANCH_B_INTERVAL_S,
        },
    ];
    let journeys = patterns.iter().flat_map(Pattern::journeys).collect();

    let station_indices = graph
        .graph
        .node_indices()
        .enumerate()
        .map(|(idx, node_idx)| (node_idx, idx))
        .collect();
    let mut context = SerializableConflictContext::from_graph(
        &graph,
        station_indices,
        Duration::seconds(RULES_MARGIN_S),
        Duration::seconds(RULES_MARGIN_S),
        false,
    )
    .with_spacing(
        Duration::seconds(RULES_HEADWAY_S),
        Duration::seconds(RULES_JUNCTION_CLEARANCE_S),
    )
    .with_handedness(TrackHandedness::RightHand);
    context.train_lengths_m.insert(line_a, BRANCH_A_TRAIN_M);
    context.train_lengths_m.insert(line_b, BRANCH_B_TRAIN_M);
    (journeys, context)
}

/// Conflict detection on [`rule_fixture`], kept apart from the R70 benches
/// so their comparison with older baselines stays like for like.
fn benchmark_conflict_rules(c: &mut Criterion) {
    let (journeys, context) = rule_fixture();
    c.bench_function("conflict_detection_rules", |b| {
        b.iter(|| detect_line_conflicts(black_box(&journeys), black_box(&context)));
    });
}

criterion_group!(benches, benchmark_conflict_detection, benchmark_conflict_rules);
criterion_main!(benches);
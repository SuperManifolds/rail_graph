use std::collections::HashSet;

use petgraph::stable_graph::NodeIndex;

use super::{apply_geographic_layout, GeographicOutcome};
use crate::models::{
    Node, ProjectSettings, RailwayGraph, StationNode, Track, TrackDirection, Tracks,
};

/// Node spacing of the default settings, in canvas units.
const SPACING: f64 = 60.0;
/// Shortfall below a gap the layout tolerates, as a share of it.
const GAP_SLACK: f64 = 1e-3;

fn add_node(
    graph: &mut RailwayGraph,
    name: &str,
    lonlat: Option<(f64, f64)>,
    passing_loop: bool,
) -> NodeIndex {
    graph.graph.add_node(Node::Station(StationNode {
        name: name.to_string(),
        position: None,
        passing_loop,
        platforms: Vec::new(),
        label_position: None,
        external_id: None,
        lonlat,
    }))
}

fn station(graph: &mut RailwayGraph, name: &str, lon: f64, lat: f64) -> NodeIndex {
    add_node(graph, name, Some((lon, lat)), false)
}

fn join(graph: &mut RailwayGraph, a: NodeIndex, b: NodeIndex, km: Option<f64>) {
    let single = vec![Track {
        direction: TrackDirection::Bidirectional,
    }];
    graph.add_track(a, b, single, km);
}

fn position(graph: &RailwayGraph, node: NodeIndex) -> (f64, f64) {
    graph.graph[node].position().expect("placed")
}

fn lay_out(graph: &mut RailwayGraph, pinned: &HashSet<NodeIndex>) -> GeographicOutcome {
    apply_geographic_layout(graph, &ProjectSettings::default(), pinned)
}

fn assert_close(actual: f64, expected: f64, what: &str) {
    assert!(
        (actual - expected).abs() < 1e-6 * expected.abs().max(1.0),
        "{what}: {actual} is not {expected}"
    );
}

#[test]
fn stations_keep_their_compass_relations() {
    let mut graph = RailwayGraph::default();
    let nodes = [
        station(&mut graph, "Bergen", 5.3351, 60.3895),
        station(&mut graph, "Voss", 6.4157, 60.6289),
        station(&mut graph, "Myrdal", 7.1225, 60.7353),
        station(&mut graph, "Oslo S", 10.7571, 59.9101),
        station(&mut graph, "Stavanger", 5.7324, 58.9662),
    ];
    for pair in nodes.windows(2) {
        join(&mut graph, pair[0], pair[1], None);
    }
    assert_eq!(
        lay_out(&mut graph, &HashSet::new()),
        GeographicOutcome::Placed
    );
    for &a in &nodes {
        for &b in &nodes {
            let lonlat = |n: NodeIndex| {
                graph.graph[n]
                    .as_station()
                    .and_then(|s| s.lonlat)
                    .expect("lonlat")
            };
            let ((lon_a, lat_a), (lon_b, lat_b)) = (lonlat(a), lonlat(b));
            let ((xa, ya), (xb, yb)) = (position(&graph, a), position(&graph, b));
            assert_eq!(
                (xb - xa).signum(),
                (lon_b - lon_a).signum(),
                "east-west of {a:?} and {b:?}"
            );
            assert_eq!(
                (yb - ya).signum(),
                (lat_a - lat_b).signum(),
                "north-south of {a:?} and {b:?}"
            );
        }
    }
}

#[test]
fn a_loop_sits_between_its_stations_by_distance() {
    let mut graph = RailwayGraph::default();
    let west = station(&mut graph, "Hønefoss", 10.0, 60.0);
    let passing_loop = add_node(&mut graph, "Sokna", None, true);
    let east = station(&mut graph, "Gol", 12.0, 60.0);
    join(&mut graph, west, passing_loop, Some(10.0));
    join(&mut graph, passing_loop, east, Some(30.0));
    // A short section elsewhere sets the scale, so the loop is far from both.
    let north = station(&mut graph, "Dombås", 10.0, 62.0);
    let next = station(&mut graph, "Dovre", 10.05, 62.0);
    join(&mut graph, north, next, None);

    assert_eq!(
        lay_out(&mut graph, &HashSet::new()),
        GeographicOutcome::Placed
    );
    let ((xw, yw), (xl, yl), (xe, _)) = (
        position(&graph, west),
        position(&graph, passing_loop),
        position(&graph, east),
    );
    assert!(
        xe - xw > 10.0 * SPACING,
        "the stations are far apart: {xw} {xe}"
    );
    assert_close(xl - xw, 0.25 * (xe - xw), "a quarter of the way along");
    assert_close(yl, yw, "on the line");
}

#[test]
fn a_dense_cluster_spreads_to_the_minimum_gaps() {
    let mut graph = RailwayGraph::default();
    let line: Vec<NodeIndex> = (0..8)
        .map(|i| {
            station(
                &mut graph,
                &format!("Line {i}"),
                8.0 + f64::from(i) * 0.5,
                60.0,
            )
        })
        .collect();
    for pair in line.windows(2) {
        join(&mut graph, pair[0], pair[1], None);
    }
    let mut cluster: Vec<NodeIndex> = (0..6)
        .map(|i| {
            station(
                &mut graph,
                &format!("Cluster {i}"),
                9.5 + f64::from(i) * 0.001,
                60.001,
            )
        })
        .collect();
    cluster.push(add_node(&mut graph, "Cluster loop", None, true));
    join(&mut graph, line[3], cluster[0], None);
    for pair in cluster.windows(2) {
        join(&mut graph, pair[0], pair[1], None);
    }

    assert_eq!(
        lay_out(&mut graph, &HashSet::new()),
        GeographicOutcome::Placed
    );
    let first: Vec<(f64, f64)> = graph
        .graph
        .node_indices()
        .map(|n| position(&graph, n))
        .collect();
    let nodes: Vec<NodeIndex> = graph.graph.node_indices().collect();
    for (i, &a) in nodes.iter().enumerate() {
        for &b in &nodes[i + 1..] {
            let ((xa, ya), (xb, yb)) = (position(&graph, a), position(&graph, b));
            let minor = |n: NodeIndex| graph.graph[n].as_station().is_some_and(|s| s.passing_loop);
            let gap = if minor(a) || minor(b) {
                SPACING / 2.0
            } else {
                SPACING
            };
            let length = (xb - xa).hypot(yb - ya);
            assert!(
                length >= gap * (1.0 - GAP_SLACK),
                "{a:?} and {b:?} are {length} apart"
            );
        }
    }

    // The same input gives the same layout.
    for node in graph.graph.node_weights_mut() {
        node.set_position(None);
    }
    assert_eq!(
        lay_out(&mut graph, &HashSet::new()),
        GeographicOutcome::Placed
    );
    let second: Vec<(f64, f64)> = graph
        .graph
        .node_indices()
        .map(|n| position(&graph, n))
        .collect();
    assert_eq!(first, second);
}

#[test]
fn pinned_stations_stay_and_new_ones_follow_their_scale() {
    let mut graph = RailwayGraph::default();
    let drammen = station(&mut graph, "Drammen", 10.0, 60.0);
    let hokksund = station(&mut graph, "Hokksund", 11.0, 60.0);
    let kongsberg = station(&mut graph, "Kongsberg", 12.0, 60.0);
    join(&mut graph, drammen, hokksund, None);
    join(&mut graph, hokksund, kongsberg, None);
    graph.graph[drammen].set_position(Some((100.0, 100.0)));
    graph.graph[hokksund].set_position(Some((400.0, 100.0)));

    let pinned = HashSet::from([drammen, hokksund]);
    assert_eq!(lay_out(&mut graph, &pinned), GeographicOutcome::Placed);
    assert_eq!(position(&graph, drammen), (100.0, 100.0));
    assert_eq!(position(&graph, hokksund), (400.0, 100.0));
    let (x, y) = position(&graph, kongsberg);
    assert_close(x, 700.0, "one more degree east");
    assert_close(y, 100.0, "same latitude");
}

#[test]
fn pinned_stations_closer_than_the_gap_stay() {
    let mut graph = RailwayGraph::default();
    let asker = station(&mut graph, "Asker", 10.0, 60.0);
    let heggedal = station(&mut graph, "Heggedal", 10.01, 60.0);
    let roken = station(&mut graph, "Røyken", 10.02, 60.0);
    join(&mut graph, asker, heggedal, None);
    join(&mut graph, heggedal, roken, None);
    graph.graph[asker].set_position(Some((100.0, 100.0)));
    graph.graph[heggedal].set_position(Some((110.0, 100.0)));

    let pinned = HashSet::from([asker, heggedal]);
    assert_eq!(lay_out(&mut graph, &pinned), GeographicOutcome::Placed);
    assert_eq!(position(&graph, asker), (100.0, 100.0));
    assert_eq!(position(&graph, heggedal), (110.0, 100.0));
    let (x, y) = position(&graph, roken);
    for (px, py) in [(100.0, 100.0), (110.0, 100.0)] {
        let length = (x - px).hypot(y - py);
        assert!(
            length >= SPACING * (1.0 - GAP_SLACK),
            "Røyken is {length} from a pin"
        );
    }
}

#[test]
fn without_two_stations_with_coordinates_nothing_moves() {
    let mut graph = RailwayGraph::default();
    let bergen = station(&mut graph, "Bergen", 5.3351, 60.3895);
    let arna = add_node(&mut graph, "Arna", None, false);
    join(&mut graph, bergen, arna, None);
    assert_eq!(
        lay_out(&mut graph, &HashSet::new()),
        GeographicOutcome::TooFewCoordinates
    );
    assert!(graph
        .graph
        .node_weights()
        .all(|node| node.position().is_none()));
}

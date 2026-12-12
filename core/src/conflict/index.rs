//! Node, edge and station facts the checks look up, put in arrays once per
//! detection run so each lookup is an index instead of a hash.

use petgraph::stable_graph::NodeIndex;

use super::types::{EdgeBlocks, SerializableConflictContext, StationInfo};

/// What a node is to the checks.
#[derive(Debug, Clone, Copy, Default)]
struct NodeFacts {
    /// Display index, for nodes that have one.
    display: Option<usize>,
    junction: bool,
    /// A junction whose routes cross at grade.
    flat_junction: bool,
}

/// What an edge is to the checks.
#[derive(Debug, Clone, Default)]
struct EdgeFacts {
    /// One track, usable both ways.
    single_track: bool,
    tracks: usize,
    /// Whether each track is usable both ways.
    bidirectional: Vec<bool>,
}

/// What a display index is to the checks.
#[derive(Debug, Clone, Copy, Default)]
struct DisplayFacts<'a> {
    station: Option<&'a StationInfo>,
    /// A junction next to an edge with two or more tracks.
    passing_junction: bool,
}

/// The lookups of one detection run, built from its context.
pub(super) struct RunIndex<'a> {
    nodes: Vec<NodeFacts>,
    edges: Vec<EdgeFacts>,
    /// Block boundaries by edge index.
    blocks: Vec<Option<&'a EdgeBlocks>>,
    displays: Vec<DisplayFacts<'a>>,
}

/// One past the largest of `keys`, or 0.
fn len_for(keys: impl Iterator<Item = usize>) -> usize {
    keys.max().map_or(0, |max| max + 1)
}

impl<'a> RunIndex<'a> {
    pub(super) fn new(ctx: &'a SerializableConflictContext) -> Self {
        Self {
            nodes: node_facts(ctx),
            edges: edge_facts(ctx),
            blocks: edge_blocks(ctx),
            displays: display_facts(ctx),
        }
    }

    fn node(&self, node: NodeIndex) -> NodeFacts {
        self.nodes.get(node.index()).copied().unwrap_or_default()
    }

    /// The display index of `node`, when it has one.
    pub(super) fn display(&self, node: NodeIndex) -> Option<usize> {
        self.node(node).display
    }

    pub(super) fn is_junction(&self, node: NodeIndex) -> bool {
        self.node(node).junction
    }

    /// Whether `node` is a junction whose routes cross at grade.
    pub(super) fn is_flat_junction(&self, node: NodeIndex) -> bool {
        self.node(node).flat_junction
    }

    /// Whether `edge` has one track, usable both ways.
    pub(super) fn is_single_track(&self, edge: usize) -> bool {
        self.edges.get(edge).is_some_and(|facts| facts.single_track)
    }

    pub(super) fn track_count(&self, edge: usize) -> usize {
        self.edges.get(edge).map_or(0, |facts| facts.tracks)
    }

    /// Whether `track` of `edge` is usable both ways.
    pub(super) fn is_bidirectional(&self, edge: usize, track: usize) -> bool {
        self.edges
            .get(edge)
            .and_then(|facts| facts.bidirectional.get(track))
            .copied()
            .unwrap_or(false)
    }

    /// The block boundaries of `edge`, when it has any.
    pub(super) fn blocks(&self, edge: usize) -> Option<&'a EdgeBlocks> {
        self.blocks.get(edge).copied().flatten()
    }

    /// Meet and platform data of the station with display index `display`.
    pub(super) fn station(&self, display: usize) -> Option<&'a StationInfo> {
        self.displays.get(display).and_then(|facts| facts.station)
    }

    /// Whether the node with display index `display` is a junction next to
    /// an edge with two or more tracks.
    pub(super) fn is_passing_junction(&self, display: usize) -> bool {
        self.displays
            .get(display)
            .is_some_and(|facts| facts.passing_junction)
    }
}

fn node_facts(ctx: &SerializableConflictContext) -> Vec<NodeFacts> {
    let len = len_for(
        ctx.station_indices
            .keys()
            .chain(&ctx.junctions)
            .chain(&ctx.grade_separated_junctions)
            .copied(),
    );
    let mut nodes = vec![NodeFacts::default(); len];
    for (&node, &display) in &ctx.station_indices {
        nodes[node].display = Some(display);
    }
    for &node in &ctx.junctions {
        nodes[node].junction = true;
        nodes[node].flat_junction = !ctx.grade_separated_junctions.contains(&node);
    }
    nodes
}

fn edge_facts(ctx: &SerializableConflictContext) -> Vec<EdgeFacts> {
    let len = len_for(
        ctx.edge_info
            .keys()
            .copied()
            .chain(ctx.track_directions.keys().map(|&(edge, _)| edge)),
    );
    let mut edges = vec![EdgeFacts::default(); len];
    for (&edge, &(single_track, tracks)) in &ctx.edge_info {
        edges[edge].single_track = single_track;
        edges[edge].tracks = tracks;
    }
    for (&(edge, track), &bidirectional) in &ctx.track_directions {
        let facts = &mut edges[edge].bidirectional;
        if facts.len() <= track {
            facts.resize(track + 1, false);
        }
        facts[track] = bidirectional;
    }
    edges
}

fn edge_blocks(ctx: &SerializableConflictContext) -> Vec<Option<&EdgeBlocks>> {
    let mut blocks = vec![None; len_for(ctx.edge_blocks.keys().copied())];
    for (&edge, edge_blocks) in &ctx.edge_blocks {
        blocks[edge] = Some(edge_blocks);
    }
    blocks
}

fn display_facts(ctx: &SerializableConflictContext) -> Vec<DisplayFacts<'_>> {
    let len = len_for(ctx.stations.keys().chain(&ctx.passing_junctions).copied());
    let mut displays = vec![DisplayFacts::default(); len];
    for (&display, station) in &ctx.stations {
        displays[display].station = Some(station);
    }
    for &display in &ctx.passing_junctions {
        displays[display].passing_junction = true;
    }
    displays
}

//! Layout ops (inventory L1-L9).

mod arrange;

use petgraph::stable_graph::NodeIndex;
use serde::{Deserialize, Serialize};

use super::{ApplyCtx, FieldSet, ObjectId, OpError, OpOutcome};
use crate::auto_layout::{self, LayoutPinning};
use crate::models::{LabelPosition, Node, Project, Stations};

/// Canvas height, in canvas units, that backend layouts arrange nodes for.
pub const LAYOUT_CANVAS_HEIGHT: f64 = 1000.0;
/// Rotation step of `RotateNodes`, in degrees.
const ROTATION_STEP_DEG: f64 = 45.0;
/// Spacing step of `AdjustSpacing`, in grid squares.
const SPACING_STEP_GRID_SQUARES: f64 = 1.0;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
pub struct NodePosition {
    pub node: ObjectId,
    pub x: f64,
    pub y: f64,
}

/// Which nodes an auto layout moves.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(rename_all = "snake_case")]
pub enum LayoutScope {
    /// Arrange every node.
    All,
    /// Keep nodes that already have a position away from the origin.
    Unpositioned,
}

/// Canvas positions are in canvas units; the layout grid is 30 units.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum LayoutOp {
    /// Move nodes to the given canvas positions.
    SetPositions { positions: Vec<NodePosition> },
    /// Rotate at least two stations by 45 degrees about `anchor` (or their
    /// centroid), snapping to the grid.
    RotateNodes {
        nodes: Vec<ObjectId>,
        clockwise: bool,
        anchor: Option<ObjectId>,
    },
    /// Put at least two stations on one straight line at the project's
    /// default node distance.
    AlignNodes { nodes: Vec<ObjectId> },
    /// Spread at least two stations one grid square further apart along
    /// their line (or closer when `increase` is false), keeping `anchor`
    /// (or the first station of the line) in place.
    AdjustSpacing {
        nodes: Vec<ObjectId>,
        increase: bool,
        anchor: Option<ObjectId>,
    },
    /// `position: None` means automatic placement.
    SetLabelPosition {
        nodes: Vec<ObjectId>,
        position: Option<LabelPosition>,
    },
    /// Run the automatic layout.
    AutoLayout { scope: LayoutScope },
    /// Turn automatic layout of new nodes on or off. Turning it on does not
    /// move anything by itself; the UI follows it with `AutoLayout`.
    SetAutoLayoutEnabled { enabled: bool },
}

impl LayoutOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "SetPositions",
        "RotateNodes",
        "AlignNodes",
        "AdjustSpacing",
        "SetLabelPosition",
        "AutoLayout",
        "SetAutoLayoutEnabled",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::SetPositions { .. } => "SetPositions",
            Self::RotateNodes { .. } => "RotateNodes",
            Self::AlignNodes { .. } => "AlignNodes",
            Self::AdjustSpacing { .. } => "AdjustSpacing",
            Self::SetLabelPosition { .. } => "SetLabelPosition",
            Self::AutoLayout { .. } => "AutoLayout",
            Self::SetAutoLayoutEnabled { .. } => "SetAutoLayoutEnabled",
        }
    }
}

/// Apply one layout op.
///
/// # Errors
/// `NotFound`, `StaleId` or `InvalidArgument` for bad ids and values.
pub(super) fn apply(
    project: &mut Project,
    op: &LayoutOp,
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    match op {
        LayoutOp::SetPositions { positions } => set_positions(project, ctx, positions),
        LayoutOp::RotateNodes {
            nodes,
            clockwise,
            anchor,
        } => {
            let angle = if *clockwise {
                ROTATION_STEP_DEG
            } else {
                -ROTATION_STEP_DEG
            };
            arrange_nodes(project, ctx, nodes, |project, stations| {
                let anchor = resolve_anchor(project, ctx, anchor.as_ref())?;
                arrange::rotate(&mut project.graph, stations, angle, anchor);
                Ok(())
            })
        }
        LayoutOp::AlignNodes { nodes } => {
            arrange_nodes(project, ctx, nodes, |project, stations| {
                let grid_squares = project.settings.default_node_distance_grid_squares;
                arrange::align(&mut project.graph, stations, grid_squares);
                Ok(())
            })
        }
        LayoutOp::AdjustSpacing {
            nodes,
            increase,
            anchor,
        } => {
            let delta = if *increase {
                SPACING_STEP_GRID_SQUARES
            } else {
                -SPACING_STEP_GRID_SQUARES
            };
            arrange_nodes(project, ctx, nodes, |project, stations| {
                let anchor = resolve_anchor(project, ctx, anchor.as_ref())?;
                arrange::adjust_spacing(&mut project.graph, stations, anchor, delta);
                Ok(())
            })
        }
        LayoutOp::SetLabelPosition { nodes, position } => {
            set_label_position(project, ctx, nodes, *position)
        }
        LayoutOp::AutoLayout { scope } => {
            auto_layout(project, *scope);
            Ok(OpOutcome::changed(FieldSet::GRAPH))
        }
        LayoutOp::SetAutoLayoutEnabled { enabled } => {
            project.settings.auto_layout_enabled = *enabled;
            Ok(OpOutcome::changed(FieldSet::SETTINGS))
        }
    }
}

fn resolve_nodes(
    project: &Project,
    ctx: &ApplyCtx,
    ids: &[ObjectId],
) -> Result<Vec<NodeIndex>, OpError> {
    ids.iter().map(|id| ctx.resolve_node(project, id)).collect()
}

fn resolve_anchor(
    project: &Project,
    ctx: &ApplyCtx,
    anchor: Option<&ObjectId>,
) -> Result<Option<NodeIndex>, OpError> {
    anchor.map(|id| ctx.resolve_node(project, id)).transpose()
}

fn set_positions(
    project: &mut Project,
    ctx: &ApplyCtx,
    positions: &[NodePosition],
) -> Result<OpOutcome, OpError> {
    if positions.is_empty() {
        return Err(OpError::InvalidArgument("positions is empty".to_string()));
    }
    let resolved = positions
        .iter()
        .map(|position| {
            if !position.x.is_finite() || !position.y.is_finite() {
                return Err(OpError::InvalidArgument(format!(
                    "position of {} must be finite",
                    position.node
                )));
            }
            Ok((
                ctx.resolve_node(project, &position.node)?,
                (position.x, position.y),
            ))
        })
        .collect::<Result<Vec<_>, OpError>>()?;
    for (node, position) in resolved {
        project.graph.set_station_position(node, position);
    }
    Ok(OpOutcome {
        touched: positions.iter().map(|position| position.node).collect(),
        ..OpOutcome::changed(FieldSet::GRAPH)
    })
}

/// Resolve at least two nodes and rearrange them with `arrange`.
fn arrange_nodes(
    project: &mut Project,
    ctx: &ApplyCtx,
    ids: &[ObjectId],
    arrange: impl FnOnce(&mut Project, &[NodeIndex]) -> Result<(), OpError>,
) -> Result<OpOutcome, OpError> {
    if ids.len() < 2 {
        return Err(OpError::InvalidArgument(
            "nodes needs at least two nodes".to_string(),
        ));
    }
    let nodes = resolve_nodes(project, ctx, ids)?;
    arrange(project, &nodes)?;
    Ok(OpOutcome {
        touched: ids.to_vec(),
        ..OpOutcome::changed(FieldSet::GRAPH)
    })
}

fn set_label_position(
    project: &mut Project,
    ctx: &ApplyCtx,
    ids: &[ObjectId],
    position: Option<LabelPosition>,
) -> Result<OpOutcome, OpError> {
    if ids.is_empty() {
        return Err(OpError::InvalidArgument("nodes is empty".to_string()));
    }
    for node in resolve_nodes(project, ctx, ids)? {
        match &mut project.graph.graph[node] {
            Node::Station(station) => station.label_position = position,
            Node::Junction(junction) => junction.label_position = position,
        }
    }
    Ok(OpOutcome {
        touched: ids.to_vec(),
        ..OpOutcome::changed(FieldSet::GRAPH)
    })
}

/// Run the automatic layout over the project's graph.
pub(super) fn auto_layout(project: &mut Project, scope: LayoutScope) {
    let pinning = match scope {
        LayoutScope::All => LayoutPinning::RearrangeAll,
        LayoutScope::Unpositioned => LayoutPinning::PreservePositioned,
    };
    auto_layout::apply_layout(
        &mut project.graph,
        LAYOUT_CANVAS_HEIGHT,
        &project.settings,
        None,
        pinning,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::line::tests::{fixture, node};
    use crate::ops::IdGenerations;

    /// Build the op before borrowing the project mutably, so ops can name
    /// nodes read from it.
    macro_rules! run {
        ($project:expr, $op:expr $(,)?) => {{
            let op = $op;
            run_op($project, op)
        }};
    }

    fn run_op(project: &mut Project, op: &LayoutOp) -> Result<OpOutcome, OpError> {
        let generations = IdGenerations::default();
        apply(
            project,
            op,
            &ApplyCtx {
                generations: &generations,
                files: None,
            },
        )
    }

    fn position(project: &Project, name: &str) -> (f64, f64) {
        let index = project.graph.get_station_index(name).expect("station");
        project.graph.graph[index].position().expect("position")
    }

    /// Bergen, Arna, Voss and Myrdal at the given positions.
    fn placed(positions: [(f64, f64); 4]) -> Project {
        let mut project = fixture();
        for (name, position) in ["Bergen", "Arna", "Voss", "Myrdal"].iter().zip(positions) {
            let index = project.graph.get_station_index(name).expect("station");
            project.graph.set_station_position(index, position);
        }
        project
    }

    fn ids(project: &Project, names: &[&str]) -> Vec<ObjectId> {
        names.iter().map(|name| node(project, name)).collect()
    }

    #[test]
    fn set_positions_moves_each_node() {
        let mut project = fixture();
        let outcome = run!(
            &mut project,
            &LayoutOp::SetPositions {
                positions: vec![
                    NodePosition {
                        node: node(&project, "Bergen"),
                        x: 30.0,
                        y: 60.0,
                    },
                    NodePosition {
                        node: node(&project, "Voss"),
                        x: 90.0,
                        y: 60.0,
                    },
                ],
            },
        )
        .expect("set");
        assert_eq!(position(&project, "Bergen"), (30.0, 60.0));
        assert_eq!(position(&project, "Voss"), (90.0, 60.0));
        assert_eq!(outcome.touched.len(), 2);
        assert!(matches!(
            run!(
                &mut project,
                &LayoutOp::SetPositions {
                    positions: vec![NodePosition {
                        node: node(&project, "Arna"),
                        x: f64::NAN,
                        y: 0.0
                    }]
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn rotate_turns_a_row_about_the_anchor_on_the_grid() {
        let mut project = placed([(0.0, 0.0), (60.0, 0.0), (120.0, 0.0), (180.0, 0.0)]);
        let nodes = ids(&project, &["Bergen", "Arna", "Voss"]);
        run!(
            &mut project,
            &LayoutOp::RotateNodes {
                nodes,
                clockwise: true,
                anchor: Some(node(&project, "Bergen")),
            },
        )
        .expect("rotate");
        assert_eq!(position(&project, "Bergen"), (0.0, 0.0));
        let (x, y) = position(&project, "Voss");
        assert!(
            (x - y).abs() < 1e-9,
            "Voss lies on the 45 degree line: {x}, {y}"
        );
        assert_eq!(position(&project, "Myrdal"), (180.0, 0.0));
    }

    #[test]
    fn rotate_a_triangle_snaps_each_station() {
        let mut project = placed([(0.0, 0.0), (90.0, 0.0), (0.0, 90.0), (500.0, 500.0)]);
        let nodes = ids(&project, &["Bergen", "Arna", "Voss"]);
        run!(
            &mut project,
            &LayoutOp::RotateNodes {
                nodes,
                clockwise: false,
                anchor: None,
            },
        )
        .expect("rotate");
        for name in ["Bergen", "Arna", "Voss"] {
            let (x, y) = position(&project, name);
            assert_eq!((x % 30.0, y % 30.0), (0.0, 0.0), "{name} is on the grid");
        }
    }

    #[test]
    fn align_spaces_stations_by_the_default_node_distance() {
        let mut project = placed([(0.0, 0.0), (50.0, 7.0), (130.0, -4.0), (500.0, 500.0)]);
        project.settings.default_node_distance_grid_squares = 3.0;
        let nodes = ids(&project, &["Bergen", "Arna", "Voss"]);
        run!(&mut project, &LayoutOp::AlignNodes { nodes }).expect("align");
        assert_eq!(position(&project, "Bergen"), (0.0, 0.0));
        assert_eq!(position(&project, "Arna"), (90.0, 0.0));
        assert_eq!(position(&project, "Voss"), (180.0, 0.0));
        assert!(matches!(
            run!(
                &mut project,
                &LayoutOp::AlignNodes {
                    nodes: ids(&project, &["Bergen"])
                }
            ),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn spacing_moves_stations_away_from_the_anchor() {
        let mut project = placed([(0.0, 0.0), (60.0, 0.0), (120.0, 0.0), (500.0, 500.0)]);
        let nodes = ids(&project, &["Bergen", "Arna", "Voss"]);
        run!(
            &mut project,
            &LayoutOp::AdjustSpacing {
                nodes: nodes.clone(),
                increase: true,
                anchor: Some(node(&project, "Arna")),
            },
        )
        .expect("increase");
        assert_eq!(position(&project, "Bergen"), (-30.0, 0.0));
        assert_eq!(position(&project, "Arna"), (60.0, 0.0));
        assert_eq!(position(&project, "Voss"), (150.0, 0.0));
        run!(
            &mut project,
            &LayoutOp::AdjustSpacing {
                nodes,
                increase: false,
                anchor: None,
            },
        )
        .expect("decrease");
        assert_eq!(position(&project, "Bergen"), (-30.0, 0.0));
        assert_eq!(position(&project, "Arna"), (30.0, 0.0));
        assert_eq!(position(&project, "Voss"), (90.0, 0.0));
    }

    #[test]
    fn label_position_applies_to_stations_and_junctions() {
        let mut project = fixture();
        let nodes = ids(&project, &["Bergen", "Voss"]);
        run!(
            &mut project,
            &LayoutOp::SetLabelPosition {
                nodes,
                position: Some(LabelPosition::TopLeft),
            },
        )
        .expect("label");
        let bergen = project.graph.get_station_index("Bergen").expect("bergen");
        let label = project.graph.graph[bergen]
            .as_station()
            .and_then(|s| s.label_position);
        assert_eq!(label, Some(LabelPosition::TopLeft));
    }

    #[test]
    fn auto_layout_places_every_node_and_the_flag_is_a_setting() {
        let mut project = fixture();
        run!(
            &mut project,
            &LayoutOp::AutoLayout {
                scope: LayoutScope::All,
            },
        )
        .expect("layout");
        assert!(project
            .graph
            .graph
            .node_weights()
            .all(|node| node.position().is_some()));
        let outcome = run!(
            &mut project,
            &LayoutOp::SetAutoLayoutEnabled { enabled: false },
        )
        .expect("flag");
        assert!(!project.settings.auto_layout_enabled);
        assert_eq!(outcome.changed, FieldSet::SETTINGS);
    }
}

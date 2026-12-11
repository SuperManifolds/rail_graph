//! View ops (inventory V6, V10, V11).

use serde::{Deserialize, Serialize};

use super::{ApplyCtx, FieldSet, ObjectId, OpError, OpOutcome};
use crate::models::{GraphView, Project, RouteDirection, Routes, ViewportState};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[cfg_attr(feature = "schema", derive(schemars::JsonSchema))]
#[serde(tag = "op")]
pub enum ViewOp {
    /// A view along the path through `waypoints` (at least two nodes, in
    /// order).
    CreateViewFromWaypoints {
        name: String,
        waypoints: Vec<ObjectId>,
    },
    /// A view named after the line that follows its forward route.
    OpenLineInView {
        line: ObjectId,
    },
    RenameView {
        view: ObjectId,
        name: String,
    },
}

impl ViewOp {
    /// Every variant name, in declaration order. [`Self::name`] matches
    /// exhaustively, and the agent API's parity test checks this list
    /// against the schema.
    pub const VARIANTS: &'static [&'static str] = &[
        "CreateViewFromWaypoints",
        "OpenLineInView",
        "RenameView",
    ];

    /// The variant name, as in the `op` tag.
    #[must_use]
    pub fn name(&self) -> &'static str {
        match self {
            Self::CreateViewFromWaypoints { .. } => "CreateViewFromWaypoints",
            Self::OpenLineInView { .. } => "OpenLineInView",
            Self::RenameView { .. } => "RenameView",
        }
    }
}

fn view_name(name: &str) -> Result<String, OpError> {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        return Err(OpError::InvalidArgument(
            "view name must not be empty".to_string(),
        ));
    }
    Ok(trimmed.to_string())
}

fn add_view(project: &mut Project, view: GraphView) -> OpOutcome {
    let id = ObjectId::View(view.id);
    project.views.push(view);
    OpOutcome {
        created: vec![id],
        touched: vec![id],
        ..OpOutcome::changed(FieldSet::VIEWS)
    }
}

fn create_from_waypoints(
    project: &mut Project,
    name: &str,
    waypoints: &[ObjectId],
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    let name = view_name(name)?;
    let nodes = waypoints
        .iter()
        .map(|id| ctx.resolve_node(project, id))
        .collect::<Result<Vec<_>, _>>()?;
    let view = GraphView::from_waypoints(name, &nodes, &project.graph)
        .map_err(OpError::InvalidArgument)?;
    Ok(add_view(project, view))
}

fn open_line_in_view(project: &mut Project, id: &ObjectId) -> Result<OpOutcome, OpError> {
    let ObjectId::Line(uuid) = id else {
        return Err(OpError::InvalidArgument(format!("{id} is not a line id")));
    };
    let line = project
        .lines
        .iter()
        .find(|line| line.id == *uuid)
        .ok_or_else(|| OpError::NotFound(id.to_string()))?;
    let edge_path: Vec<usize> = line
        .forward_route
        .iter()
        .map(|segment| segment.edge_index)
        .collect();
    let no_route = || OpError::InvalidArgument(format!("line {} has no forward route", line.name));
    if edge_path.is_empty() {
        return Err(no_route());
    }
    let (from, to) = project
        .graph
        .get_route_endpoints(&line.forward_route, RouteDirection::Forward);
    let (Some(from), Some(to)) = (from, to) else {
        return Err(no_route());
    };
    let view = GraphView {
        id: uuid::Uuid::new_v4(),
        name: line.name.clone(),
        viewport_state: ViewportState::default(),
        station_range: Some((from, to)),
        edge_path: Some(edge_path),
        source_line_id: Some(line.id),
    };
    Ok(add_view(project, view))
}

fn rename_view(project: &mut Project, id: &ObjectId, name: &str) -> Result<OpOutcome, OpError> {
    let name = view_name(name)?;
    let ObjectId::View(uuid) = id else {
        return Err(OpError::InvalidArgument(format!("{id} is not a view id")));
    };
    let view = project
        .views
        .iter_mut()
        .find(|view| view.id == *uuid)
        .ok_or_else(|| OpError::NotFound(id.to_string()))?;
    view.set_name(name);
    Ok(OpOutcome {
        touched: vec![*id],
        ..OpOutcome::changed(FieldSet::VIEWS)
    })
}

pub(super) fn apply(
    project: &mut Project,
    op: &ViewOp,
    ctx: &ApplyCtx,
) -> Result<OpOutcome, OpError> {
    match op {
        ViewOp::CreateViewFromWaypoints { name, waypoints } => {
            create_from_waypoints(project, name, waypoints, ctx)
        }
        ViewOp::OpenLineInView { line } => open_line_in_view(project, line),
        ViewOp::RenameView { view, name } => rename_view(project, view, name),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ops::line::tests::{fixture, node, r10};
    use crate::ops::IdGenerations;

    fn run(project: &mut Project, op: &ViewOp) -> Result<OpOutcome, OpError> {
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

    fn created_view(project: &Project, outcome: &OpOutcome) -> GraphView {
        let ObjectId::View(uuid) = outcome.created[0] else {
            panic!("view id")
        };
        project
            .views
            .iter()
            .find(|v| v.id == uuid)
            .cloned()
            .expect("view")
    }

    #[test]
    fn waypoint_views_follow_the_path_through_the_waypoints() {
        let mut project = fixture();
        let op = ViewOp::CreateViewFromWaypoints {
            name: " Bergen - Myrdal ".to_string(),
            waypoints: vec![node(&project, "Bergen"), node(&project, "Myrdal")],
        };
        let outcome = run(&mut project, &op).expect("create");
        let view = created_view(&project, &outcome);
        assert_eq!(view.name, "Bergen - Myrdal");
        assert_eq!(view.edge_path.as_ref().map(Vec::len), Some(3));
        let one = ViewOp::CreateViewFromWaypoints {
            name: "One".to_string(),
            waypoints: vec![node(&project, "Bergen")],
        };
        assert!(matches!(
            run(&mut project, &one),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn line_views_take_the_forward_route() {
        let mut project = fixture();
        let line = r10(&project);
        let outcome = run(&mut project, &ViewOp::OpenLineInView { line }).expect("open");
        let view = created_view(&project, &outcome);
        let route: Vec<usize> = project.lines[0]
            .forward_route
            .iter()
            .map(|s| s.edge_index)
            .collect();
        assert_eq!(view.name, "R10");
        assert_eq!(view.edge_path, Some(route));
        assert_eq!(view.source_line_id, Some(project.lines[0].id));

        project.lines[0].forward_route.clear();
        assert!(matches!(
            run(&mut project, &ViewOp::OpenLineInView { line }),
            Err(OpError::InvalidArgument(_))
        ));
    }

    #[test]
    fn rename_trims_and_rejects_empty_names() {
        let mut project = fixture();
        project.views = vec![GraphView::default_main_line(&project.graph)];
        let view = ObjectId::View(project.views[0].id);
        run(
            &mut project,
            &ViewOp::RenameView {
                view,
                name: " Vossebanen ".to_string(),
            },
        )
        .expect("rename");
        assert_eq!(project.views[0].name, "Vossebanen");
        assert!(run(
            &mut project,
            &ViewOp::RenameView {
                view,
                name: "  ".to_string()
            }
        )
        .is_err());
    }
}

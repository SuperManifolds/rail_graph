//! The periodic timetable solver as an MCP tool. It solves a copy of the
//! project off the async runtime and returns a proposal; nothing is applied.

use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use railgraph_core::models::Project;
use railgraph_core::ops::{IdGenerations, ObjectId, Op};
use railgraph_core::solver::{
    self, DwellBounds, FleetNeed, ModelStats, OffsetBounds, Place, Proposal, RuleKind,
    SolveRequest, SolveStatus, SupplementBounds, Unresolved,
};
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::CallToolResult;
use rmcp::{schemars, tool, tool_router, ErrorData};
use serde::{Deserialize, Serialize};

use super::dto::{self, Ids};
use super::read_tools::{respond, run_blocking, AgentServer};

#[derive(Debug, Deserialize, schemars::JsonSchema)]
pub struct SolveTimetableParams {
    /// Lines the solver may retime (line:<uuid>). Each needs an auto
    /// schedule (frequency, first and last departures).
    pub line_ids: Vec<String>,
    /// Base period in seconds; every line's frequency must divide it.
    /// Default: the least common multiple of the frequencies.
    pub period_s: Option<i64>,
    /// Default: shifts up to half each line's headway, which reaches every
    /// offset.
    pub offset_bounds: Option<OffsetBounds>,
    /// Default: up to 120 s more dwell at each stop.
    pub dwell_bounds: Option<DwellBounds>,
    /// Default: up to 10 % more running time per leg (stop to stop).
    pub supplement_bounds: Option<SupplementBounds>,
    /// Minimum terminus turnaround for lines without their own
    /// `min_turnaround_s`. Default 300.
    pub min_turnaround_s: Option<i64>,
    /// Lines (line:<uuid>) held as they are; their trains still constrain
    /// the others.
    pub fixed_lines: Option<Vec<String>>,
    /// Seconds the solve may take, at most 600. Default 30.
    pub time_limit_s: Option<f64>,
}

/// A rule the proposed timetable still breaks.
#[derive(Debug, Serialize)]
struct UnresolvedDto {
    rule: RuleKind,
    /// Section id (edge:<index>@<generation>) for section rules.
    section: Option<String>,
    /// Node id (node:<index>@<generation>) for platform, meet, turnaround
    /// and junction rules.
    node: Option<String>,
    /// The section's end stations or the node's name.
    place_name: String,
    line1: String,
    direction1: &'static str,
    line2: String,
    direction2: &'static str,
    /// Seconds by which the rule is broken.
    slack_s: f64,
}

#[derive(Debug, Serialize)]
struct FleetDto {
    line: String,
    name: String,
    headway_s: i64,
    cycle_s: i64,
    fleet: u32,
    layovers_s: Vec<i64>,
    closed: bool,
    fleet_in_save: Option<u32>,
}

#[derive(Debug, Serialize)]
struct SolveTimetableResult {
    status: SolveStatus,
    period_s: i64,
    objective: f64,
    solve_time_s: f64,
    /// Pass these to `apply_ops` unchanged, as one step.
    ops: Vec<Op>,
    fleet: Vec<FleetDto>,
    unresolved: Vec<UnresolvedDto>,
    current_slack_s: f64,
    slack_s: f64,
    stats: ModelStats,
}

fn line_id(line: uuid::Uuid) -> String {
    ObjectId::Line(line).to_string()
}

/// Line ids in the order given, without repeats.
pub(super) fn parse_lines(project: &Project, texts: &[String]) -> Result<Vec<uuid::Uuid>, String> {
    let mut ids = Vec::with_capacity(texts.len());
    for text in texts {
        let id = match text.parse::<ObjectId>() {
            Ok(ObjectId::Line(id)) if project.lines.iter().any(|l| l.id == id) => id,
            Ok(ObjectId::Line(_)) => return Err(format!("{text} not found")),
            _ => return Err(format!("'{text}' is not a line id (line:<uuid>)")),
        };
        if !ids.contains(&id) {
            ids.push(id);
        }
    }
    Ok(ids)
}

fn request(project: &Project, params: SolveTimetableParams) -> Result<SolveRequest, String> {
    Ok(SolveRequest {
        line_ids: parse_lines(project, &params.line_ids)?,
        fixed_lines: parse_lines(project, &params.fixed_lines.unwrap_or_default())?,
        period_s: params.period_s,
        offset_bounds: params.offset_bounds.unwrap_or_default(),
        dwell_bounds: params.dwell_bounds.unwrap_or_default(),
        supplement_bounds: params.supplement_bounds.unwrap_or_default(),
        min_turnaround_s: params.min_turnaround_s,
        time_limit_s: params.time_limit_s,
    })
}

fn unresolved_dto(ids: &Ids, broken: &Unresolved) -> UnresolvedDto {
    let graph = &ids.graph.graph;
    let (section, node, place_name) = match broken.place {
        Place::Section(edge) => {
            let ends = graph.edge_endpoints(EdgeIndex::new(edge));
            let name = ends.map_or_else(String::new, |(a, b)| {
                format!("{} - {}", ids.node_name(a), ids.node_name(b))
            });
            (Some(ids.edge(edge)), None, name)
        }
        Place::Node(node) => {
            let node = NodeIndex::new(node);
            (None, Some(ids.node(node)), ids.node_name(node))
        }
    };
    UnresolvedDto {
        rule: broken.rule,
        section,
        node,
        place_name,
        line1: line_id(broken.line1),
        direction1: dto::direction(broken.forward1),
        line2: line_id(broken.line2),
        direction2: dto::direction(broken.forward2),
        slack_s: broken.slack_s,
    }
}

fn fleet_dto(project: &Project, need: &FleetNeed) -> FleetDto {
    FleetDto {
        line: line_id(need.line),
        name: project
            .lines
            .iter()
            .find(|l| l.id == need.line)
            .map(|l| l.name.clone())
            .unwrap_or_default(),
        headway_s: need.headway_s,
        cycle_s: need.cycle_s,
        fleet: need.fleet,
        layovers_s: need.layovers_s.clone(),
        closed: need.closed,
        fleet_in_save: need.fleet_in_save,
    }
}

fn result_dto(project: &Project, generations: &IdGenerations, proposal: Proposal) -> SolveTimetableResult {
    let ids = Ids {
        generations,
        graph: &project.graph,
    };
    SolveTimetableResult {
        status: proposal.status,
        period_s: proposal.period_s,
        objective: proposal.objective,
        solve_time_s: proposal.solve_time_s,
        fleet: proposal.fleet.iter().map(|need| fleet_dto(project, need)).collect(),
        unresolved: proposal.unresolved.iter().map(|b| unresolved_dto(&ids, b)).collect(),
        ops: proposal.ops,
        current_slack_s: proposal.current_slack_s,
        slack_s: proposal.slack_s,
        stats: proposal.stats,
    }
}

#[tool_router(router = solver_tool_router, vis = "pub(super)")]
impl AgentServer {
    #[tool(
        description = "Propose a conflict-free periodic timetable for lines with auto schedules (PESP solver). Per line and direction it picks a departure shift, extra dwell at stops and running-time supplements per leg, within the bounds, so that single-track, headway, block, platform, junction and meet rules hold between every pair of trains, and each line turns at its termini in at least its minimum turnaround. Applies nothing: returns status (optimal, feasible = time limit hit with every rule holding, infeasible = proven impossible within the bounds, unresolved = time limit hit with rules still broken), ops (ShiftLine, SetWaitTime, SetSegmentDuration) to pass unchanged to apply_ops as one step, fleet per line (ceil(cycle / headway), the cycle including layovers), and unresolved: the rules the timetable still breaks, with place, lines, directions and seconds of slack. With infeasible or unresolved, ops are the least-slack compromise. Limit: it solves the base periodic pattern only; peak extras, night thinning and manual departures are not optimised, and lines in manual schedule mode are refused. After applying a proposal, run get_conflicts over the whole week to validate."
    )]
    async fn solve_timetable(
        &self,
        Parameters(params): Parameters<SolveTimetableParams>,
    ) -> Result<CallToolResult, ErrorData> {
        let read = self.state.read(|view| {
            request(view.project, params)
                .map(|request| (view.project.clone(), view.generations.clone(), request))
        });
        let (project, generations, request) = match read {
            Ok(read) => read,
            Err(message) => return respond::<()>(Err(message)),
        };
        let result = run_blocking(move || {
            let proposal = solver::solve(&project, &request);
            proposal.map(|p| result_dto(&project, &generations, p))
        })
        .await?;
        respond(result.map_err(|e| e.to_string()))
    }
}

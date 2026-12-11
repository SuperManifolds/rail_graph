use crate::components::{
    day_selector::DaySelector,
    error_list::ErrorList,
    graph_canvas::GraphCanvas,
    legend::Legend,
    sidebar::Sidebar
};
use crate::conflict::Conflict;
#[allow(unused_imports)]
use crate::logging::log;
use railgraph_core::ops::{IdGenerations, LegendOp, ObjectId};
use railgraph_core::ui_actions::{parse_conflict_time, UiAction};
use crate::constants::BASE_MIDNIGHT;
use crate::models::{Line, RailwayGraph, GraphView, Stations, Routes};
use crate::train_journey::TrainJourney;
use leptos::{component, view, Signal, IntoView, SignalGet, SignalGetUntracked, SignalWith, SignalWithUntracked, create_signal, create_memo, ReadSignal, WriteSignal, SignalUpdate, SignalSet, create_effect, Callable};
use petgraph::visit::EdgeRef;

/// How long a view waits for a conflict the agent named to appear in its
/// conflict list.
const CONFLICT_WAIT_MS: u64 = 5_000;

#[inline]
fn compute_display_nodes(
    view: Option<GraphView>,
    graph: ReadSignal<RailwayGraph>,
) -> Signal<Vec<(petgraph::stable_graph::NodeIndex, crate::models::Node)>> {
    Signal::derive(move || {
        let current_graph = graph.get();
        if let Some(ref graph_view) = view {
            graph_view.get_nodes_for_display(&current_graph)
        } else {
            current_graph.get_all_nodes_ordered()
        }
    })
}

fn compute_edge_path(
    view: Option<GraphView>,
    graph: ReadSignal<RailwayGraph>,
) -> Signal<Vec<usize>> {
    Signal::derive(move || {
        let current_graph = graph.get();
        if let Some(ref graph_view) = view {
            // Use view's edge_path if available, otherwise calculate from station_range
            let edge_path = if let Some(ref edge_path) = graph_view.edge_path {
                edge_path.clone()
            } else if let Some((from, to)) = graph_view.station_range {
                // Calculate edge path from station range
                current_graph.find_path_between_nodes(from, to)
                    .map(|edges| edges.iter().map(|e| e.index()).collect())
                    .unwrap_or_default()
            } else {
                Vec::new()
            };

            // Log the computed edge path
            log!("View '{}' edge_path: {:?}", graph_view.name, edge_path);

            edge_path
        } else {
            // No view - return empty edge path (full view mode not using edge matching)
            log!("No view - using full graph");
            Vec::new()
        }
    })
}

fn build_station_index_mapping(graph: &RailwayGraph) -> std::collections::HashMap<usize, usize> {
    // Build a map from conflict detection indices (enumeration of all nodes)
    // to display indices (BFS order of all nodes)
    // This matches how conflicts are created in worker_bridge.rs
    //
    // Note: This duplicates BFS logic from get_all_nodes_ordered() because we need
    // the mapping from enumeration indices to BFS positions, not just the BFS order itself.
    // Conflicts store station indices as node_indices().enumerate(), but rendering uses BFS order.

    // First, create NodeIndex -> enumeration index (what conflicts use)
    let node_to_enum_idx: std::collections::HashMap<_, _> = graph.graph.node_indices()
        .enumerate()
        .map(|(enum_idx, node_idx)| (node_idx, enum_idx))
        .collect();

    // Second, map enumeration indices to display indices via BFS
    let mut map = std::collections::HashMap::new();
    let mut seen = std::collections::HashSet::new();
    let mut queue = std::collections::VecDeque::new();
    let mut display_idx = 0;

    let Some(start_node) = graph.graph.node_indices().next() else {
        return map;
    };

    queue.push_back(start_node);
    seen.insert(start_node);

    while let Some(node_idx) = queue.pop_front() {
        if let Some(&enum_idx) = node_to_enum_idx.get(&node_idx) {
            map.insert(enum_idx, display_idx);
        }
        display_idx += 1;

        for edge in graph.graph.edges(node_idx) {
            let target = edge.target();
            if seen.insert(target) {
                queue.push_back(target);
            }
        }
    }

    // Handle disconnected nodes
    for node_idx in graph.graph.node_indices() {
        if !seen.insert(node_idx) {
            continue;
        }
        if let Some(&enum_idx) = node_to_enum_idx.get(&node_idx) {
            map.insert(enum_idx, display_idx);
        }
        display_idx += 1;
    }

    map
}

#[inline]
fn compute_station_index_map(
    view: Option<GraphView>,
    graph: ReadSignal<RailwayGraph>,
) -> leptos::Memo<std::collections::HashMap<usize, usize>> {
    leptos::create_memo(move |_| {
        let current_graph = graph.get();
        if let Some(ref graph_view) = view {
            graph_view.build_station_index_map(&current_graph)
        } else {
            build_station_index_mapping(&current_graph)
        }
    })
}

/// The conflict in `conflicts` that `get_conflicts` reported with these
/// fields, matched by its stations, weekday and time of day.
fn find_reported_conflict<'a>(
    conflicts: &'a [Conflict],
    graph: &RailwayGraph,
    generations: &IdGenerations,
    reported: (&str, &ObjectId, &ObjectId),
) -> Option<&'a Conflict> {
    use chrono::Datelike;
    let (time, node1, node2) = reported;
    let (day, clock) = parse_conflict_time(time).ok()?;
    let detection_index = |id: &ObjectId| {
        let node = generations.resolve_node(graph, id).ok()?;
        graph.graph.node_indices().position(|index| index == node)
    };
    let (first, second) = (detection_index(node1)?, detection_index(node2)?);
    conflicts.iter().find(|conflict| {
        conflict.station1_idx == first
            && conflict.station2_idx == second
            && conflict.time.time() == clock
            && day.is_none_or(|day| conflict.time.weekday() == day)
    })
}

/// Seconds of `time` after midnight of the first day, when on the time axis.
fn visualization_seconds(time: chrono::NaiveDateTime) -> Option<i64> {
    let seconds = (time - BASE_MIDNIGHT).num_seconds();
    (0..=railgraph_core::ui_actions::MAX_VISUALIZATION_TIME_S)
        .contains(&seconds)
        .then_some(seconds)
}

/// Change a display option. Display options are not undoable.
fn dispatch_legend(op: LegendOp) {
    crate::state_sync::dispatch(vec![railgraph_core::ops::Op::Legend(op)], "Display options");
}

#[component]
#[allow(clippy::too_many_lines)]
#[must_use]
pub fn TimeGraph(
    lines: ReadSignal<Vec<Line>>,
    folders: ReadSignal<Vec<crate::models::LineFolder>>,
    graph: ReadSignal<RailwayGraph>,
    legend: ReadSignal<crate::models::Legend>,
    settings: ReadSignal<crate::models::ProjectSettings>,
    #[prop(optional)]
    view: Option<GraphView>,
    train_journeys: ReadSignal<std::collections::HashMap<uuid::Uuid, TrainJourney>>,
    selected_day: ReadSignal<Option<chrono::Weekday>>,
    set_selected_day: WriteSignal<Option<chrono::Weekday>>,
    raw_conflicts: Signal<Vec<Conflict>>,
    #[prop(optional)] is_calculating_conflicts: Option<ReadSignal<bool>>,
    on_create_view: leptos::Callback<railgraph_core::ops::ViewOp>,
    on_viewport_change: leptos::Callback<crate::models::ViewportState>,
    #[prop(optional)]
    on_open_changelog: Option<leptos::Callback<()>>,
    sidebar_visible: ReadSignal<bool>,
    generations: ReadSignal<IdGenerations>,
    highlights: Signal<crate::presence::Highlights>,
) -> impl IntoView {
    let (visualization_time, set_visualization_time) =
        create_signal(chrono::Local::now().naive_local());

    create_effect(move |_| {
        let seconds = visualization_seconds(visualization_time.get());
        crate::ui_dispatch::update_state(|state| state.visualization_time_s = seconds);
    });
    leptos::on_cleanup(|| crate::ui_dispatch::update_state(|state| state.visualization_time_s = None));

    // Extract legend signals
    let show_conflicts = Signal::derive(move || legend.get().show_conflicts);
    let show_line_blocks = Signal::derive(move || legend.get().show_line_blocks);
    let spacing_mode = Signal::derive(move || legend.get().spacing_mode);

    let set_show_conflicts = move |show: bool| dispatch_legend(LegendOp::SetShowConflicts { show });
    let set_show_line_blocks = move |show: bool| dispatch_legend(LegendOp::SetShowLineBlocks { show });
    let set_spacing_mode = move |mode: crate::models::SpacingMode| dispatch_legend(LegendOp::SetSpacingMode { mode });

    // Track hovered journey for block visualization
    let (hovered_journey_id, set_hovered_journey_id) = create_signal(None::<uuid::Uuid>);

    // Track which lines currently have editors open (for dimming other journeys)
    let (edited_line_ids, set_edited_line_ids) = create_signal(std::collections::HashSet::<uuid::Uuid>::new());

    create_effect(move |_| {
        let editors: Vec<ObjectId> = edited_line_ids.get().into_iter().map(ObjectId::Line).collect();
        crate::ui_dispatch::update_state(|state| state.open_editors = editors);
    });

    // Callbacks for line editor open/close
    let on_line_editor_opened = leptos::Callback::new(move |line_id: uuid::Uuid| {
        set_edited_line_ids.update(|ids| {
            ids.insert(line_id);
        });
    });

    let on_line_editor_closed = leptos::Callback::new(move |line_id: uuid::Uuid| {
        set_edited_line_ids.update(|ids| {
            ids.remove(&line_id);
        });
    });

    // Filter journeys for this view
    let (filtered_journeys, set_filtered_journeys) = create_signal(std::collections::HashMap::<uuid::Uuid, TrainJourney>::new());

    let view_for_journeys = view.clone();
    create_effect(move |_| {
        let all_journeys = train_journeys.get();
        if let Some(ref graph_view) = view_for_journeys {
            // Filter journeys to only those with visible stations in this view
            let current_graph = graph.get();
            let all_journeys_vec: Vec<TrainJourney> = all_journeys.values().cloned().collect();
            let filtered_vec = graph_view.filter_journeys(&all_journeys_vec, &current_graph);
            let filtered_map: std::collections::HashMap<_, _> = filtered_vec.into_iter()
                .map(|j| (j.id, j))
                .collect();
            set_filtered_journeys.set(filtered_map);
        } else {
            // No view, show all journeys
            set_filtered_journeys.set(all_journeys);
        }
    });

    // Get nodes (stations and junctions) to display based on view
    let display_stations = compute_display_nodes(view.clone(), graph);
    // Get edge path for journey rendering
    let view_edge_path = compute_edge_path(view.clone(), graph);
    // Build station index mapping for conflict rendering
    let station_idx_map = compute_station_index_map(view.clone(), graph);

    // Filter conflicts for this view (use display_stations to avoid re-computing nodes)
    let conflicts = {
        let view = view.clone();
        Signal::derive(move || {
            let all_conflicts = raw_conflicts.get();
            if let Some(ref graph_view) = view {
                let current_graph = graph.get();
                let journeys_map = filtered_journeys.get();
                let journeys_vec: Vec<TrainJourney> = journeys_map.values().cloned().collect();
                graph_view.filter_conflicts(&all_conflicts, &current_graph, &journeys_vec)
            } else {
                all_conflicts
            }
        })
    };

    let conflicts_memo = create_memo(move |_| conflicts.get());

    // Signal for panning to conflicts
    let (pan_to_conflict, set_pan_to_conflict) = create_signal(None::<(f64, f64)>);

    let (reported_conflict, set_reported_conflict) = create_signal(None::<(String, ObjectId, ObjectId)>);
    let pending_conflict = leptos::store_value(0u64);
    crate::ui_dispatch::subscribe(move |action| match action {
        UiAction::SetVisualizationTime { time_s } => {
            set_visualization_time.set(BASE_MIDNIGHT + chrono::Duration::seconds(*time_s));
        }
        UiAction::GoToConflict { time, node1, node2, position: _ } => {
            pending_conflict.update_value(|pending| *pending += 1);
            set_reported_conflict.set(Some((time.clone(), *node1, *node2)));
            let serial = pending_conflict.get_value();
            let give_up = move || {
                if pending_conflict.try_get_value() == Some(serial) && reported_conflict.get_untracked().is_some() {
                    leptos::logging::warn!("GoToConflict: no such conflict in this view");
                    set_reported_conflict.set(None);
                }
            };
            leptos::set_timeout(give_up, std::time::Duration::from_millis(CONFLICT_WAIT_MS));
        }
        _ => {}
    });

    // Go to the conflict the agent named once this view's conflict list has
    // it (detection may still be running after a tab switch).
    create_effect(move |_| {
        let Some((time, node1, node2)) = reported_conflict.get() else { return };
        let target = conflicts_memo.with(|conflicts| {
            let current_graph = graph.get_untracked();
            let conflict = generations.with_untracked(|generations| {
                find_reported_conflict(conflicts, &current_graph, generations, (&time, &node1, &node2))
            })?;
            station_idx_map.with(|idx_map| crate::components::error_list::conflict_target(conflict, idx_map))
        });
        if let Some(target) = target {
            set_reported_conflict.set(None);
            set_pan_to_conflict.set(Some(target));
        }
    });

    // Double-clicking a journey opens its line's editor on the Schedule tab
    let on_journey_double_click = leptos::Callback::new(move |line_id: uuid::Uuid| {
        crate::ui_dispatch::run(UiAction::OpenLineEditor {
            line: ObjectId::Line(line_id),
            tab: railgraph_core::ui_actions::LineEditorTab::Schedule,
        });
    });

    // Sidebar width state
    let initial_sidebar_width = view.as_ref().map_or(320.0, |v| v.viewport_state.sidebar_width);
    let (sidebar_width, set_sidebar_width) = create_signal(initial_sidebar_width);

    // Callback for when sidebar width changes
    let view_for_sidebar = view.clone();
    let on_sidebar_width_change = leptos::Callback::new(move |new_width: f64| {
        let viewport_state = view_for_sidebar.as_ref().map_or(
            crate::models::ViewportState::default(),
            |v| v.viewport_state.clone()
        );
        let mut updated_state = viewport_state;
        updated_state.sidebar_width = new_width;
        on_viewport_change.call(updated_state);
    });

    crate::ui_dispatch::subscribe(move |action| {
        if let UiAction::SetSidebarWidth { width } = action {
            let width = width.clamp(crate::components::sidebar::MIN_SIDEBAR_WIDTH, crate::components::sidebar::MAX_SIDEBAR_WIDTH);
            set_sidebar_width.set(width);
            on_sidebar_width_change.call(width);
        }
    });

    // Wrap on_viewport_change to always include current sidebar_width
    let wrapped_viewport_change = leptos::Callback::new(move |mut viewport_state: crate::models::ViewportState| {
        viewport_state.sidebar_width = sidebar_width.get_untracked();
        on_viewport_change.call(viewport_state);
    });

    view! {
        <div class="time-graph-container">
            <div class="main-content">
                <GraphCanvas
                    graph=graph
                    train_journeys=filtered_journeys
                    visualization_time=visualization_time
                    set_visualization_time=set_visualization_time
                    show_conflicts=show_conflicts
                    show_line_blocks=show_line_blocks
                    spacing_mode=spacing_mode
                    hovered_journey_id=hovered_journey_id
                    set_hovered_journey_id=set_hovered_journey_id
                    conflicts_memo=conflicts_memo
                    pan_to_conflict_signal=pan_to_conflict
                    display_stations=display_stations
                    station_idx_map=station_idx_map
                    view_edge_path=view_edge_path
                    initial_viewport={view.as_ref().map_or(crate::models::ViewportState::default(), |v| v.viewport_state.clone())}
                    on_viewport_change=wrapped_viewport_change
                    edited_line_ids=edited_line_ids
                    sidebar_width=sidebar_width
                    on_journey_double_click=on_journey_double_click
                    generations=generations
                    highlights=highlights
                />
            </div>
            {move || sidebar_visible.get().then(|| view! {
                <Sidebar
                    lines=lines
                    folders=folders
                    settings=settings
                    on_create_view=on_create_view
                    on_line_editor_opened=on_line_editor_opened
                    on_line_editor_closed=on_line_editor_closed
                    sidebar_width=sidebar_width
                    set_sidebar_width=set_sidebar_width
                    on_width_change=Some(on_sidebar_width_change)
                    on_open_changelog=on_open_changelog
                    header_children=Some(Box::new(move || view! {
                        <DaySelector
                            selected_day=selected_day
                            set_selected_day=set_selected_day
                        />
                        <ErrorList
                            conflicts=conflicts
                            on_conflict_click=move |time_fraction, station_pos| {
                                set_pan_to_conflict.set(Some((time_fraction, station_pos)));
                            }
                            graph=graph
                            station_idx_map=station_idx_map
                            is_calculating=is_calculating_conflicts
                        />
                    }.into_view().into()))
                    footer_children=Some(Box::new(move || view! {
                        <Legend
                            show_conflicts=show_conflicts
                            set_show_conflicts=set_show_conflicts
                            show_line_blocks=show_line_blocks
                            set_show_line_blocks=set_show_line_blocks
                            spacing_mode=spacing_mode
                            set_spacing_mode=set_spacing_mode
                        />
                    }.into_view().into()))
                />
            })}
        </div>
    }
}


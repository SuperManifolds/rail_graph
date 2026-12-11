use leptos::{component, view, IntoView, ReadSignal, WriteSignal, Callback, SignalGet, SignalGetUntracked, SignalSet, SignalWith, SignalWithUntracked, Callable, use_context, create_signal, Signal};
use petgraph::stable_graph::NodeIndex;
use railgraph_core::ops::{IdGenerations, InfraOp, LayoutOp, ObjectId, Op};
use crate::models::{RailwayGraph, Stations, UserSettings};
use crate::components::label_position_grid::LabelPositionGrid;

const SELECTION_PADDING: f64 = 20.0;

/// The multi-selection of the infrastructure view and the ops that act on
/// it. Layout ops ask for the selection bounds to follow the moved stations
/// once the change arrives.
#[derive(Clone, Copy)]
pub struct SelectionOps {
    pub selected: ReadSignal<Vec<NodeIndex>>,
    pub set_selected: WriteSignal<Vec<NodeIndex>>,
    pub anchor: ReadSignal<Option<NodeIndex>>,
    pub generations: ReadSignal<IdGenerations>,
    pub set_bounds_pending: WriteSignal<bool>,
}

impl SelectionOps {
    fn node_id(self, node: NodeIndex) -> ObjectId {
        self.generations.with_untracked(|generations| generations.node_id(node))
    }

    /// Ids of the selected nodes, or `None` when fewer than `min` are selected.
    fn selected_ids(self, min: usize) -> Option<Vec<ObjectId>> {
        let nodes = self.selected.get_untracked();
        if nodes.is_empty() || nodes.len() < min {
            return None;
        }
        Some(nodes.into_iter().map(|node| self.node_id(node)).collect())
    }

    fn anchor_id(self) -> Option<ObjectId> {
        self.anchor.get_untracked().map(|node| self.node_id(node))
    }

    fn infra(self, min: usize, label: &str, op: impl FnOnce(Vec<ObjectId>) -> InfraOp) {
        if let Some(nodes) = self.selected_ids(min) {
            crate::state_sync::dispatch(vec![Op::Infra(op(nodes))], label);
        }
    }

    fn layout(self, min: usize, label: &str, op: impl FnOnce(Vec<ObjectId>) -> LayoutOp) {
        if let Some(nodes) = self.selected_ids(min) {
            self.set_bounds_pending.set(true);
            crate::state_sync::dispatch(vec![Op::Layout(op(nodes))], label);
        }
    }

    pub fn delete(self) {
        self.infra(1, "Delete stations", |nodes| InfraOp::DeleteNodes { nodes });
        self.set_selected.set(Vec::new());
    }

    pub fn add_platform(self) {
        self.infra(1, "Add platform", |nodes| InfraOp::AddPlatformToNodes { nodes });
    }

    pub fn remove_platform(self) {
        self.infra(1, "Remove platform", |nodes| InfraOp::RemovePlatformFromNodes { nodes });
    }

    pub fn add_track(self) {
        self.infra(2, "Add track", |nodes| InfraOp::AddTrackBetween { nodes });
    }

    pub fn remove_track(self) {
        self.infra(2, "Remove track", |nodes| InfraOp::RemoveTrackBetween { nodes });
    }

    pub fn rotate(self, clockwise: bool) {
        let anchor = self.anchor_id();
        self.layout(2, "Rotate stations", |nodes| LayoutOp::RotateNodes { nodes, clockwise, anchor });
    }

    pub fn align(self) {
        self.layout(2, "Align stations", |nodes| LayoutOp::AlignNodes { nodes });
    }

    pub fn adjust_spacing(self, increase: bool) {
        let anchor = self.anchor_id();
        self.layout(2, "Adjust spacing", |nodes| LayoutOp::AdjustSpacing { nodes, increase, anchor });
    }

    /// Set the label position of the selected nodes and drop their cached
    /// label placements.
    pub fn set_label_position(
        self,
        position: Option<crate::models::LabelPosition>,
        topology_cache: leptos::StoredValue<std::cell::RefCell<crate::components::infrastructure_canvas::renderer::TopologyCache>>,
    ) {
        let Some(nodes) = self.selected_ids(1) else { return };
        topology_cache.with_value(|cache| {
            if let Some((_, ref mut label_cache)) = cache.borrow_mut().label_cache {
                for node in self.selected.get_untracked() {
                    label_cache.remove(&node);
                }
            }
        });
        crate::state_sync::dispatch(
            vec![Op::Layout(LayoutOp::SetLabelPosition { nodes, position })],
            "Set label position",
        );
    }
}

/// Recalculate selection bounds based on current station positions
pub fn update_selection_bounds(
    graph: &RailwayGraph,
    stations: &[NodeIndex],
    set_selection_bounds: WriteSignal<Option<(f64, f64, f64, f64)>>,
) {
    if stations.is_empty() {
        set_selection_bounds.set(None);
        return;
    }

    let positions: Vec<(f64, f64)> = stations.iter()
        .filter_map(|&idx| graph.get_station_position(idx))
        .collect();

    if positions.is_empty() {
        set_selection_bounds.set(None);
        return;
    }

    let (first_x, first_y) = positions[0];
    let mut min_x = first_x;
    let mut max_x = first_x;
    let mut min_y = first_y;
    let mut max_y = first_y;

    for &(x, y) in &positions[1..] {
        min_x = min_x.min(x);
        max_x = max_x.max(x);
        min_y = min_y.min(y);
        max_y = max_y.max(y);
    }

    // Add padding to ensure bounds are always clickable, especially for linear selections
    min_x -= SELECTION_PADDING;
    max_x += SELECTION_PADDING;
    min_y -= SELECTION_PADDING;
    max_y += SELECTION_PADDING;

    set_selection_bounds.set(Some((min_x, max_x, min_y, max_y)));
}

#[component]
#[must_use]
#[allow(clippy::similar_names)]
#[allow(clippy::too_many_lines)]
pub fn MultiSelectToolbar(
    /// Selected stations
    selected_stations: ReadSignal<Vec<NodeIndex>>,
    /// Selection box start (if Some, user is currently selecting)
    selection_box_start: ReadSignal<Option<(f64, f64)>>,
    /// Graph to calculate centroid position
    graph: Signal<RailwayGraph>,
    /// Zoom level for positioning
    zoom: ReadSignal<f64>,
    /// Pan offset X
    pan_x: ReadSignal<f64>,
    /// Pan offset Y
    pan_y: ReadSignal<f64>,
    /// Callback for Rotate Clockwise operation
    #[prop(optional)]
    on_rotate_cw: Option<Callback<()>>,
    /// Callback for Rotate Counter-Clockwise operation
    #[prop(optional)]
    on_rotate_ccw: Option<Callback<()>>,
    /// Callback for Align operation
    #[prop(optional)]
    on_align: Option<Callback<()>>,
    /// Callback for Increase Spacing operation
    #[prop(optional)]
    on_increase_spacing: Option<Callback<()>>,
    /// Callback for Decrease Spacing operation
    #[prop(optional)]
    on_decrease_spacing: Option<Callback<()>>,
    /// Callback for Add Platform operation
    #[prop(optional)]
    on_add_platform: Option<Callback<()>>,
    /// Callback for Remove Platform operation
    #[prop(optional)]
    on_remove_platform: Option<Callback<()>>,
    /// Callback for Add Track operation
    #[prop(optional)]
    on_add_track: Option<Callback<()>>,
    /// Callback for Remove Track operation
    #[prop(optional)]
    on_remove_track: Option<Callback<()>>,
    /// Callback for Delete operation
    #[prop(optional)]
    on_delete: Option<Callback<()>>,
    /// Callback for Set Label Position operation
    #[prop(optional)]
    on_set_label_position: Option<Callback<Option<crate::models::LabelPosition>>>,
) -> impl IntoView {
    // Calculate toolbar position based on selected stations centroid
    let toolbar_position = move || {
        let stations = selected_stations.get();
        if stations.is_empty() {
            return (0.0, 0.0);
        }

        let current_graph = graph.get();
        let mut sum_x = 0.0;
        let mut sum_y = 0.0;
        let mut count = 0;

        for &idx in &stations {
            if let Some((x, y)) = current_graph.get_station_position(idx) {
                sum_x += x;
                sum_y += y;
                count += 1;
            }
        }

        if count == 0 {
            return (0.0, 0.0);
        }

        // Use centroid for stable positioning during rotation
        let center_x = sum_x / f64::from(count);
        let center_y = sum_y / f64::from(count);

        // Convert world coordinates to screen coordinates
        let zoom_val = zoom.get();
        let pan_x_offset = pan_x.get();
        let pan_y_offset = pan_y.get();
        let screen_x = center_x * zoom_val + pan_x_offset;
        let screen_y = center_y * zoom_val + pan_y_offset;

        (screen_x, screen_y)
    };

    // Get user settings to format shortcuts
    let (user_settings, _) = use_context::<(ReadSignal<UserSettings>, WriteSignal<UserSettings>)>()
        .expect("UserSettings context not found");

    // Helper to format title with shortcut hint
    let format_title_with_shortcut = move |base_title: String, shortcut_id: &str| -> String {
        user_settings.with(|settings| {
            if let Some(Some(shortcut)) = settings.keyboard_shortcuts.shortcuts.get(shortcut_id) {
                let is_mac = crate::models::is_mac_platform();
                let is_windows = cfg!(target_os = "windows");
                let shortcut_text = shortcut.format(is_mac, is_windows);
                if !shortcut_text.is_empty() {
                    return format!("{base_title} ({shortcut_text})");
                }
            }
            base_title
        })
    };

    // State for label position grid
    let (label_grid_open, set_label_grid_open) = create_signal(false);

    // Calculate current label position state for selected nodes
    let label_position_state = move || {
        use crate::components::label_position_grid::LabelPositionState;

        let stations = selected_stations.get();
        if stations.is_empty() {
            return LabelPositionState::Auto;
        }

        let current_graph = graph.get();
        let mut positions: Vec<Option<crate::models::LabelPosition>> = Vec::new();

        for &idx in &stations {
            if let Some(node) = current_graph.graph.node_weight(idx) {
                let pos = match node {
                    crate::models::Node::Station(station) => station.label_position,
                    crate::models::Node::Junction(junction) => junction.label_position,
                };
                positions.push(pos);
            }
        }

        if positions.is_empty() {
            return LabelPositionState::Auto;
        }

        // Check if all positions are the same
        let first = positions[0];
        let all_same = positions.iter().all(|&p| p == first);

        if all_same {
            match first {
                Some(pos) => LabelPositionState::Single(pos),
                None => LabelPositionState::Auto,
            }
        } else {
            LabelPositionState::Mixed
        }
    };

    view! {
        {move || {
            let stations = selected_stations.get();
            // Don't show toolbar if empty or currently selecting
            if stations.is_empty() || selection_box_start.get().is_some() {
                view! { <></> };
                return ().into_view();
            }

            let (x, y) = toolbar_position();
            let count = stations.len();

            view! {
                <div
                    class="multi-select-toolbar"
                    style:left=format!("{}px", x)
                    style:top=format!("{}px", y - 5.0)
                >
                    <button
                        class="toolbar-button"
                        title=format_title_with_shortcut(
                            format!("Rotate {} station{} counter-clockwise 45°", count, if count == 1 { "" } else { "s" }),
                            "multi_select_rotate_ccw"
                        )
                        on:click=move |_| {
                            if let Some(callback) = on_rotate_ccw {
                                callback.call(());
                            }
                        }
                    >
                        <i class="fa-solid fa-rotate-left"></i>
                    </button>
                    <button
                        class="toolbar-button"
                        title=format_title_with_shortcut(
                            format!("Rotate {} station{} clockwise 45°", count, if count == 1 { "" } else { "s" }),
                            "multi_select_rotate_cw"
                        )
                        on:click=move |_| {
                            if let Some(callback) = on_rotate_cw {
                                callback.call(());
                            }
                        }
                    >
                        <i class="fa-solid fa-rotate-right"></i>
                    </button>
                    <button
                        class="toolbar-button"
                        title=format_title_with_shortcut(
                            format!("Align {} station{} horizontally or vertically", count, if count == 1 { "" } else { "s" }),
                            "multi_select_align"
                        )
                        on:click=move |_| {
                            if let Some(callback) = on_align {
                                callback.call(());
                            }
                        }
                    >
                        <i class="fa-solid fa-align-center"></i>
                    </button>
                    <button
                        class="toolbar-button"
                        title=format_title_with_shortcut(
                            format!("Decrease spacing between {} station{}", count, if count == 1 { "" } else { "s" }),
                            "multi_select_decrease_spacing"
                        )
                        on:click=move |_| {
                            if let Some(callback) = on_decrease_spacing {
                                callback.call(());
                            }
                        }
                    >
                        <i class="fa-solid fa-down-left-and-up-right-to-center"></i>
                    </button>
                    <button
                        class="toolbar-button"
                        title=format_title_with_shortcut(
                            format!("Increase spacing between {} station{}", count, if count == 1 { "" } else { "s" }),
                            "multi_select_increase_spacing"
                        )
                        on:click=move |_| {
                            if let Some(callback) = on_increase_spacing {
                                callback.call(());
                            }
                        }
                    >
                        <i class="fa-solid fa-up-right-and-down-left-from-center"></i>
                    </button>
                    <div class="dropdown-wrapper">
                        <button
                            class="toolbar-button"
                            title=format_title_with_shortcut(
                                format!("Set label position for {} node{}", count, if count == 1 { "" } else { "s" }),
                                "multi_select_label_position"
                            )
                            on:click=move |_| {
                                set_label_grid_open.set(!label_grid_open.get());
                            }
                        >
                            {move || {
                                use crate::components::label_position_grid::LabelPositionState;
                                match label_position_state() {
                                    LabelPositionState::Single(pos) => {
                                        use crate::models::LabelPosition;
                                        match pos {
                                            LabelPosition::TopLeft => view! { <span>"↖"</span> }.into_view(),
                                            LabelPosition::Top => view! { <span>"↑"</span> }.into_view(),
                                            LabelPosition::TopRight => view! { <span>"↗"</span> }.into_view(),
                                            LabelPosition::Left => view! { <span>"←"</span> }.into_view(),
                                            LabelPosition::Right => view! { <span>"→"</span> }.into_view(),
                                            LabelPosition::BottomLeft => view! { <span>"↙"</span> }.into_view(),
                                            LabelPosition::Bottom => view! { <span>"↓"</span> }.into_view(),
                                            LabelPosition::BottomRight => view! { <span>"↘"</span> }.into_view(),
                                        }
                                    }
                                    LabelPositionState::Auto => view! { <span>"⊙"</span> }.into_view(),
                                    LabelPositionState::Mixed => view! { <i class="fa-solid fa-tag"></i> }.into_view(),
                                }
                            }}
                        </button>

                        <LabelPositionGrid
                            is_open=Signal::derive(move || label_grid_open.get())
                            on_select=Callback::new(move |pos: Option<crate::models::LabelPosition>| {
                                if let Some(callback) = on_set_label_position {
                                    callback.call(pos);
                                }
                            })
                            current_state=Signal::derive(label_position_state)
                        />
                    </div>

                    <div class="toolbar-divider"></div>

                    <div class="toolbar-section">
                        <div class="toolbar-section-icon">
                            <i class="fa-solid fa-person-walking-luggage"></i>
                        </div>
                        <button
                            class="toolbar-button"
                            title=format_title_with_shortcut(
                                format!("Add platform to {} station{}", count, if count == 1 { "" } else { "s" }),
                                "multi_select_add_platform"
                            )
                            on:click=move |_| {
                                if let Some(callback) = on_add_platform {
                                    callback.call(());
                                }
                            }
                        >
                            <i class="fa-solid fa-plus"></i>
                        </button>
                        <button
                            class="toolbar-button"
                            title=format_title_with_shortcut(
                                format!("Remove last platform from {} station{}", count, if count == 1 { "" } else { "s" }),
                                "multi_select_remove_platform"
                            )
                            on:click=move |_| {
                                if let Some(callback) = on_remove_platform {
                                    callback.call(());
                                }
                            }
                        >
                            <i class="fa-solid fa-minus"></i>
                        </button>
                    </div>

                    <div class="toolbar-divider"></div>

                    <div class="toolbar-section">
                        <div class="toolbar-section-icon rail-icon"></div>
                        <button
                            class="toolbar-button"
                            title=format_title_with_shortcut(
                                "Add track between selected stations".to_string(),
                                "multi_select_add_track"
                            )
                            on:click=move |_| {
                                if let Some(callback) = on_add_track {
                                    callback.call(());
                                }
                            }
                        >
                            <i class="fa-solid fa-plus"></i>
                        </button>
                        <button
                            class="toolbar-button"
                            title=format_title_with_shortcut(
                                "Remove track between selected stations".to_string(),
                                "multi_select_remove_track"
                            )
                            on:click=move |_| {
                                if let Some(callback) = on_remove_track {
                                    callback.call(());
                                }
                            }
                        >
                            <i class="fa-solid fa-minus"></i>
                        </button>
                    </div>

                    <div class="toolbar-divider"></div>

                    <button
                        class="toolbar-button toolbar-button-danger"
                        title=format_title_with_shortcut(
                            format!("Delete {} station{}", count, if count == 1 { "" } else { "s" }),
                            "multi_select_delete"
                        )
                        on:click=move |_| {
                            if let Some(callback) = on_delete {
                                callback.call(());
                            }
                        }
                    >
                        <i class="fa-solid fa-trash"></i>
                    </button>
                </div>
            }.into_view()
        }}
    }
}

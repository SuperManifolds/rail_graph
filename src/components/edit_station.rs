use crate::components::native_window::NativeWindow;
use crate::models::{Platform, RailwayGraph};
use crate::window_protocol::{EditStationInit, EditStationResult};
use leptos::{component, event_target_value, view, IntoView, ReadSignal, Signal, SignalGet, SignalWithUntracked};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use petgraph::visit::EdgeRef;
use railgraph_core::ops::{IdGenerations, ObjectId};
use std::rc::Rc;

/// Called with an edge, whether trains arrive at the station over it, and
/// the chosen default platform (`None` for automatic).
pub type TrackDefaultsCallback = Rc<dyn Fn(EdgeIndex, bool, Option<usize>)>;

#[derive(Clone, Debug, PartialEq)]
pub struct ConnectedTrack {
    pub edge_index: EdgeIndex,
    pub other_station_name: String,
    pub is_incoming: bool,
    pub current_default_platform: Option<usize>,
}

#[component]
pub fn TrackPlatformSelect(
    edge_index: EdgeIndex,
    other_station_name: String,
    is_incoming: bool,
    platforms: Signal<Vec<Platform>>,
    connected_tracks: Signal<Vec<ConnectedTrack>>,
    on_update: TrackDefaultsCallback,
) -> impl IntoView {
    view! {
        <div class="track-default-platform">
            <label>{other_station_name}</label>
            <select
                class="platform-select"
                prop:value=move || {
                    // Look up current value from signal to ensure reactivity
                    let current = connected_tracks.get()
                        .iter()
                        .find(|t| t.edge_index == edge_index)
                        .and_then(|t| t.current_default_platform);

                    current.map_or_else(|| "auto".to_string(), |i| i.to_string())
                }
                on:change=move |ev| {
                    let value = event_target_value(&ev);
                    let platform_idx = if value == "auto" {
                        None
                    } else {
                        value.parse::<usize>().ok()
                    };
                    on_update(edge_index, is_incoming, platform_idx);
                }
            >
                <option value="auto">
                    {move || {
                        let all_platforms = platforms.get();
                        if is_incoming {
                            if let Some(last_platform) = all_platforms.last() {
                                format!("Auto ({})", last_platform.name)
                            } else {
                                "Auto".to_string()
                            }
                        } else if let Some(first_platform) = all_platforms.first() {
                            format!("Auto ({})", first_platform.name)
                        } else {
                            "Auto".to_string()
                        }
                    }}
                </option>
                {move || {
                    let current_platforms = platforms.get();
                    (0..current_platforms.len()).map(|i| {
                        let platform = current_platforms[i].clone();
                        view! {
                            <option value=i.to_string()>
                                {platform.name}
                            </option>
                        }
                    }).collect::<Vec<_>>()
                }}
            </select>
        </div>
    }
}

#[must_use]
pub fn load_connected_tracks(station_idx: NodeIndex, graph: &RailwayGraph) -> Vec<ConnectedTrack> {
    let mut tracks = Vec::new();

    // Outgoing edges (departing from this station)
    for edge_ref in graph.graph.edges(station_idx) {
        let target = edge_ref.target();
        let edge_idx = edge_ref.id();
        let track_segment = edge_ref.weight();

        if let Some(other_name) = graph.get_node_name(target) {
            tracks.push(ConnectedTrack {
                edge_index: edge_idx,
                other_station_name: format!("→ {other_name}"),
                is_incoming: false,
                current_default_platform: track_segment.default_platform_source,
            });
        }
    }

    // Incoming edges (arriving at this station)
    for edge_ref in graph.graph.edges_directed(station_idx, petgraph::Direction::Incoming) {
        let source = edge_ref.source();
        let edge_idx = edge_ref.id();
        let track_segment = edge_ref.weight();

        if let Some(other_name) = graph.get_node_name(source) {
            tracks.push(ConnectedTrack {
                edge_index: edge_idx,
                other_station_name: format!("← {other_name}"),
                is_incoming: true,
                current_default_platform: track_segment.default_platform_target,
            });
        }
    }

    tracks
}

#[component]
pub fn EditStation(
    editing_station: ReadSignal<Option<NodeIndex>>,
    on_close: Rc<dyn Fn()>,
    on_delete: Rc<dyn Fn(NodeIndex, ObjectId)>,
    graph: ReadSignal<RailwayGraph>,
    generations: ReadSignal<IdGenerations>,
) -> impl IntoView {
    let is_open = Signal::derive(move || editing_station.get().is_some());

    let on_close_for_window = on_close.clone();
    let on_close_for_result = on_close.clone();

    let result_handler: Box<dyn Fn(String)> = Box::new(move |json: String| {
        match serde_json::from_str::<EditStationResult>(&json) {
            Ok(EditStationResult::Delete { station_idx, node }) => {
                on_delete(NodeIndex::new(station_idx), node);
            }
            Err(e) => {
                leptos::logging::error!("Failed to parse EditStationResult: {}", e);
            }
        }
        on_close_for_result();
    });

    view! {
        <NativeWindow
            is_open=is_open
            title=Signal::derive(|| "Edit Station".to_string())
            on_close=move || on_close_for_window()
            window_type="edit-station"
            init_data=Signal::derive(move || {
                let Some(station_idx) = editing_station.get() else {
                    return String::new();
                };
                let current_graph = graph.get();

                let (station_name, is_passing_loop, platforms) = current_graph
                    .graph
                    .node_weight(station_idx)
                    .and_then(|node| node.as_station())
                    .map(|station| {
                        (
                            station.name.clone(),
                            station.passing_loop,
                            station.platforms.clone(),
                        )
                    })
                    .unwrap_or_default();

                serde_json::to_string(&EditStationInit {
                    station_idx: station_idx.index(),
                    station_name,
                    is_passing_loop,
                    platforms,
                    node: generations.with_untracked(|generations| generations.node_id(station_idx)),
                }).unwrap_or_default()
            })
            on_result=result_handler
            size=(500, 550)
            position_key="edit-station"
        />
    }
}

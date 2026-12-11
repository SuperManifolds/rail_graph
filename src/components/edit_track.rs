use crate::components::native_window::NativeWindow;
use crate::models::{RailwayGraph, Line};
use crate::window_protocol::EditTrackInit;
use leptos::{component, IntoView, ReadSignal, Signal, SignalGet, SignalWithUntracked, view};
use petgraph::stable_graph::EdgeIndex;
use railgraph_core::ops::IdGenerations;
use std::rc::Rc;

/// Opens the track editor window, which saves and deletes through ops itself.
#[component]
pub fn EditTrack(
    editing_track: ReadSignal<Option<EdgeIndex>>,
    on_close: Rc<dyn Fn()>,
    graph: ReadSignal<RailwayGraph>,
    lines: ReadSignal<Vec<Line>>,
    settings: ReadSignal<crate::models::ProjectSettings>,
    generations: ReadSignal<IdGenerations>,
) -> impl IntoView {
    let is_open = Signal::derive(move || editing_track.get().is_some());

    view! {
        <NativeWindow
            is_open=is_open
            title=Signal::derive(|| "Edit Track".to_string())
            on_close=move || on_close()
            window_type="edit-track"
            init_data=Signal::derive(move || {
                let Some(edge_idx) = editing_track.get() else {
                    return String::new();
                };
                let current_graph = graph.get();
                let current_lines = lines.get();

                let (tracks, distance) = current_graph
                    .graph
                    .edge_weight(edge_idx)
                    .map(|ts| (ts.tracks.clone(), ts.distance))
                    .unwrap_or_default();

                let (from_name, to_name) = current_graph
                    .graph
                    .edge_endpoints(edge_idx)
                    .map(|(from, to)| {
                        let f = current_graph.graph.node_weight(from).map_or_else(String::new, railgraph_core::models::Node::display_name);
                        let t = current_graph.graph.node_weight(to).map_or_else(String::new, railgraph_core::models::Node::display_name);
                        (f, t)
                    })
                    .unwrap_or_default();

                let edge_index = edge_idx.index();
                let affected: Vec<String> = current_lines
                    .iter()
                    .filter(|line| line.uses_edge(edge_index))
                    .map(|line| line.name.clone())
                    .collect();

                serde_json::to_string(&EditTrackInit {
                    edge_idx: edge_idx.index(),
                    tracks,
                    distance,
                    from_station_name: from_name,
                    to_station_name: to_name,
                    affected_lines: affected,
                    track_handedness: settings.get().track_handedness,
                    edge: generations.with_untracked(|generations| generations.edge_id(edge_idx)),
                }).unwrap_or_default()
            })
            size=(500, 450)
            position_key="edit-track"
        />
    }
}

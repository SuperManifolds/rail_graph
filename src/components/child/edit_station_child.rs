use crate::components::connect_to_station::ConnectToStation;
use crate::components::edit_station::{
    load_connected_tracks, ConnectedTrack, TrackDefaultsCallback, TrackPlatformSelect,
};
use crate::components::platform_editor::PlatformEditor;
use crate::models::{Platform, StationNode};
use crate::state_sync::ProjectMirror;
use crate::window_protocol::{EditStationInit, EditStationResult};
use leptos::{
    component, create_memo, create_rw_signal, create_signal, event_target_checked,
    event_target_value, view, For, IntoView, RwSignal, Show, Signal, SignalGet,
    SignalGetUntracked, SignalSet, SignalWith, SignalWithUntracked, WriteSignal,
};
use super::{close_window, commit, commit_and_close};
use petgraph::stable_graph::{EdgeIndex, NodeIndex};
use railgraph_core::ops::{EdgeEnd, InfraOp, ObjectId, Op, StationField};
use std::rc::Rc;

/// The edited station as the backend has it, while the editor's id still
/// names it.
fn backend_station(project: ProjectMirror, station: NodeIndex, id: ObjectId) -> Signal<Option<StationNode>> {
    create_memo(move |_| {
        let current = project.generations.with(|generations| generations.node_id(station));
        if current != id {
            return None;
        }
        project.graph.with(|graph| {
            graph
                .graph
                .node_weight(station)
                .and_then(|node| node.as_station())
                .cloned()
        })
    })
    .into()
}

/// The form's fields, each following the backend until the user edits it.
#[derive(Clone, Copy)]
struct StationForm {
    name: RwSignal<String>,
    passing_loop: RwSignal<bool>,
    platforms: RwSignal<Vec<Platform>>,
}

impl StationForm {
    fn new(init: &EditStationInit, backend: Signal<Option<StationNode>>) -> Self {
        let form = Self {
            name: create_rw_signal(init.station_name.clone()),
            passing_loop: create_rw_signal(init.is_passing_loop),
            platforms: create_rw_signal(init.platforms.clone()),
        };
        crate::state_sync::follow(
            Signal::derive(move || backend.with(|s| s.as_ref().map(|s| s.name.clone()))),
            form.name,
        );
        crate::state_sync::follow(
            Signal::derive(move || backend.with(|s| s.as_ref().map(|s| s.passing_loop))),
            form.passing_loop,
        );
        crate::state_sync::follow(
            Signal::derive(move || backend.with(|s| s.as_ref().map(|s| s.platforms.clone()))),
            form.platforms,
        );
        form
    }

    fn platform_names(platforms: &[Platform]) -> Vec<String> {
        platforms.iter().map(|platform| platform.name.clone()).collect()
    }

    /// One op per field that differs from the backend's station (every field
    /// when the station is gone, so the backend reports why).
    fn changed_fields(self, node: ObjectId, backend: Option<&StationNode>) -> Vec<Op> {
        let name = self.name.get_untracked();
        let passing_loop = self.passing_loop.get_untracked();
        let platforms = Self::platform_names(&self.platforms.get_untracked());
        let mut fields = Vec::new();
        if backend.is_none_or(|station| station.name != name) {
            fields.push(StationField::Name(name));
        }
        if backend.is_none_or(|station| station.passing_loop != passing_loop) {
            fields.push(StationField::PassingLoop(passing_loop));
        }
        if backend.is_none_or(|station| Self::platform_names(&station.platforms) != platforms) {
            fields.push(StationField::Platforms(platforms));
        }
        fields
            .into_iter()
            .map(|field| Op::Infra(InfraOp::EditStation { node, field }))
            .collect()
    }
}

/// Default platforms and new connections apply at once, each as one step.
fn build_track_defaults_handler(
    project: ProjectMirror,
    set_error: WriteSignal<Option<String>>,
) -> TrackDefaultsCallback {
    Rc::new(move |edge: EdgeIndex, is_incoming: bool, platform: Option<usize>| {
        let edge = project.generations.with_untracked(|generations| generations.edge_id(edge));
        // Trains arriving over an incoming edge stop at its target.
        let end = if is_incoming { EdgeEnd::Target } else { EdgeEnd::Source };
        let op = InfraOp::SetTrackDefaultPlatform { edge, end, platform };
        commit(vec![Op::Infra(op)], "Set default platform", set_error);
    })
}

fn build_add_connection_handler(
    project: ProjectMirror,
    station: ObjectId,
    set_error: WriteSignal<Option<String>>,
) -> Rc<dyn Fn(NodeIndex)> {
    Rc::new(move |connect_to: NodeIndex| {
        let other = project.generations.with_untracked(|generations| generations.node_id(connect_to));
        let op = InfraOp::AddTrack {
            a: station,
            b: other,
            tracks: 1,
            distance: None,
        };
        commit(vec![Op::Infra(op)], "Add connection", set_error);
    })
}

/// The station editor window. It mirrors the backend's project, so it
/// follows changes made elsewhere, and saves only the fields the user
/// changed, as ops on the station id it was opened with.
#[component]
#[must_use]
pub fn EditStationChild(init: EditStationInit, session: String) -> impl IntoView {
    let station_idx_raw = init.station_idx;
    let station_node_idx = NodeIndex::new(station_idx_raw);
    let node = init.node;
    let window_label = crate::tauri_bridge::get_current_window_label().unwrap_or_default();
    let project = crate::state_sync::mirror(&window_label);
    let backend = backend_station(project, station_node_idx, node);
    let form = StationForm::new(&init, backend);
    let (editing_station, _) = create_signal(Some(station_node_idx));
    let (error, set_error) = create_signal(None::<String>);

    let connected_tracks: Signal<Vec<ConnectedTrack>> = create_memo(move |_| {
        if backend.with(Option::is_none) {
            return Vec::new();
        }
        project.graph.with(|graph| load_connected_tracks(station_node_idx, graph))
    })
    .into();

    let on_update_track_defaults = build_track_defaults_handler(project, set_error);
    let handle_add_connection = build_add_connection_handler(project, node, set_error);

    let handle_save = move |_| {
        if form.name.with(String::is_empty) || form.platforms.with(Vec::is_empty) {
            return;
        }
        let ops = backend.with_untracked(|station| form.changed_fields(node, station.as_ref()));
        commit_and_close(ops, "Edit station", set_error);
    };

    let session_delete = session.clone();
    let handle_delete = move |_| {
        let result = EditStationResult::Delete {
            station_idx: station_idx_raw,
            node,
        };
        let json = serde_json::to_string(&result).unwrap_or_default();
        let event_name = format!("result:{session_delete}");
        leptos::spawn_local(async move {
            let _ = crate::tauri_bridge::emit_event(&event_name, &json).await;
        });
    };

    let handle_cancel = move |_| close_window();

    view! {
        <div class="add-station-form">
            <div class="form-field">
                <label>"Station Name"</label>
                <input
                    type="text"
                    prop:value=move || form.name.get()
                    on:input=move |ev| form.name.set(event_target_value(&ev))
                />
            </div>
            <div class="form-field">
                <label>
                    <input
                        type="checkbox"
                        prop:checked=move || form.passing_loop.get()
                        on:change=move |ev| form.passing_loop.set(event_target_checked(&ev))
                    />
                    " Passing Loop"
                </label>
            </div>
            <PlatformEditor
                platforms=form.platforms.read_only()
                set_platforms=form.platforms.write_only()
                is_passing_loop=form.passing_loop.read_only()
            />

            <ConnectToStation
                current_station=editing_station
                graph=project.graph
                on_add_connection=handle_add_connection
            />

            <div class="form-section">
                <h3>"Default Platforms for Tracks"</h3>
                <p class="help-text">"Set which platform trains use by default when arriving from each direction"</p>
                <For
                    each=move || connected_tracks.get()
                    key=|track| track.edge_index.index()
                    children=move |track: ConnectedTrack| {
                        view! {
                            <TrackPlatformSelect
                                edge_index=track.edge_index
                                other_station_name=track.other_station_name
                                is_incoming=track.is_incoming
                                platforms=form.platforms.into()
                                connected_tracks=connected_tracks
                                on_update=on_update_track_defaults.clone()
                            />
                        }
                    }
                />
            </div>

            <Show when=move || error.with(Option::is_some)>
                <div class="mapper-error">{move || error.get().unwrap_or_default()}</div>
            </Show>

            <div class="form-buttons">
                <button class="danger" on:click=handle_delete>"Delete"</button>
                <div class="flex-spacer"></div>
                <button on:click=handle_cancel>"Cancel"</button>
                <button class="primary" on:click=handle_save>"Save"</button>
            </div>
        </div>
    }
}

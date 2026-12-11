use super::{close_window, commit_and_close};
use crate::components::track_editor::TrackEditor;
use crate::import::shared::create_tracks_with_count;
use crate::models::{TrackDirection, TrackSegment};
use crate::state_sync::ProjectMirror;
use crate::window_protocol::EditTrackInit;
use leptos::{
    component, create_memo, create_rw_signal, create_signal, event_target_value, view, IntoView,
    Show, Signal, SignalGet, SignalGetUntracked, SignalSet, SignalUpdate, SignalWith,
};
use petgraph::stable_graph::EdgeIndex;
use railgraph_core::ops::{DistanceChange, InfraOp, ObjectId, Op};

/// The edited edge as the backend has it, while the editor's id still names it.
fn backend_segment(project: ProjectMirror, edge: EdgeIndex, id: ObjectId) -> Signal<Option<TrackSegment>> {
    create_memo(move |_| {
        let current = project.generations.with(|generations| generations.edge_id(edge));
        if current != id {
            return None;
        }
        project.graph.with(|graph| graph.graph.edge_weight(edge).cloned())
    })
    .into()
}

fn distance_text(distance: Option<f64>) -> String {
    distance.map(|d| d.to_string()).unwrap_or_default()
}

fn parse_distance(text: &str) -> Option<f64> {
    text.trim().parse::<f64>().ok().filter(|d| *d > 0.0)
}

/// The track editor window. It mirrors the backend's project, so it follows
/// changes made elsewhere, and saves only the fields the user changed, as an
/// op on the edge id it was opened with.
#[component]
#[must_use]
pub fn EditTrackChild(init: EditTrackInit) -> impl IntoView {
    let edge = init.edge;
    let handedness = init.track_handedness;
    let window_label = crate::tauri_bridge::get_current_window_label().unwrap_or_default();
    let project = crate::state_sync::mirror(&window_label);
    let backend = backend_segment(project, EdgeIndex::new(init.edge_idx), edge);

    let tracks = create_rw_signal(init.tracks);
    let distance = create_rw_signal(distance_text(init.distance));
    crate::state_sync::follow(
        Signal::derive(move || backend.with(|s| s.as_ref().map(|s| s.tracks.clone()))),
        tracks,
    );
    crate::state_sync::follow(
        Signal::derive(move || backend.with(|s| s.as_ref().map(|s| distance_text(s.distance)))),
        distance,
    );
    let (from_station_name, _) = create_signal(init.from_station_name);
    let (to_station_name, _) = create_signal(init.to_station_name);
    let affected_lines = init.affected_lines;
    let (error, set_error) = create_signal(None::<String>);

    let handle_save = move |_| {
        let current_tracks = tracks.get_untracked();
        if current_tracks.is_empty() {
            return;
        }
        let parsed_distance = parse_distance(&distance.get_untracked());
        let base = backend.get_untracked();
        let tracks_changed = base.as_ref().is_none_or(|segment| segment.tracks != current_tracks);
        let distance_changed = base.as_ref().is_none_or(|segment| segment.distance != parsed_distance);
        let ops = if tracks_changed || distance_changed {
            vec![Op::Infra(InfraOp::EditTrack {
                edge,
                tracks: tracks_changed.then_some(current_tracks),
                distance: distance_changed
                    .then_some(parsed_distance.map_or(DistanceChange::Clear, DistanceChange::Km)),
            })]
        } else {
            Vec::new()
        };
        commit_and_close(ops, "Edit track", set_error);
    };

    let handle_delete = move |_| {
        commit_and_close(vec![Op::Infra(InfraOp::DeleteTrack { edge })], "Delete track", set_error);
    };

    let handle_cancel = move |_| close_window();

    let handle_add_track = move || {
        tracks.update(|t| {
            let new_count = t.len() + 1;
            *t = create_tracks_with_count(new_count, handedness);
        });
    };

    let handle_remove_track = move |_index: usize| {
        tracks.update(|t| {
            if t.len() > 1 {
                let new_count = t.len() - 1;
                *t = create_tracks_with_count(new_count, handedness);
            }
        });
    };

    let handle_change_direction = move |index: usize, new_direction: TrackDirection| {
        tracks.update(|t| {
            if index < t.len() {
                t[index].direction = new_direction;
            }
        });
    };

    view! {
        <div class="add-station-form">
            <div class="track-stations">
                <strong>{move || from_station_name.get()}</strong>
                " ↔ "
                <strong>{move || to_station_name.get()}</strong>
            </div>

            {if affected_lines.is_empty() {
                leptos::view! {}.into_view()
            } else {
                let lines_text = affected_lines.join(", ");
                leptos::view! {
                    <div class="track-warning">
                        <i class="fa-solid fa-triangle-exclamation"></i>
                        <div class="warning-content">
                            <strong>"Warning:"</strong>
                            " Changes to this track will affect the following lines: "
                            <span class="affected-lines">{lines_text}</span>
                            <div class="warning-note">
                                "These lines may need to be updated if track directions no longer match their routes."
                            </div>
                        </div>
                    </div>
                }.into_view()
            }}

            <div class="form-field">
                <label>"Distance (km, optional)"</label>
                <input
                    type="text"
                    placeholder="e.g., 5.2"
                    prop:value=move || distance.get()
                    on:input=move |ev| distance.set(event_target_value(&ev))
                />
            </div>

            <div class="form-field">
                <label>"Tracks"</label>
                <TrackEditor
                    tracks=tracks.read_only()
                    from_station_name=from_station_name
                    to_station_name=to_station_name
                    on_add_track=handle_add_track
                    on_remove_track=handle_remove_track
                    on_change_direction=handle_change_direction
                />
            </div>

            <Show when=move || error.with(Option::is_some)>
                <div class="mapper-error">{move || error.get().unwrap_or_default()}</div>
            </Show>

            <div class="form-buttons">
                <button class="danger" on:click=handle_delete>"Delete Track"</button>
                <div class="flex-spacer"></div>
                <button on:click=handle_cancel>"Cancel"</button>
                <button class="primary" on:click=handle_save>"Save"</button>
            </div>
        </div>
    }
}

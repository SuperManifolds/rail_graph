pub mod add_station_child;
pub mod create_view_child;
pub mod csv_mapper_child;
pub mod edit_junction_child;
pub mod edit_station_child;
pub mod edit_track_child;
pub mod line_editor_child;
pub mod nimby_selector_child;
pub mod project_manager_child;
pub mod settings_child;

use crate::models::RailwayGraph;
use crate::state_sync::ProjectMirror;
use leptos::{create_memo, Signal, SignalSet, SignalWith, WriteSignal};
use railgraph_core::ops::{ObjectId, Op};

/// What `read` finds in the backend's graph for the edited object, while the
/// editor's id still names it: `None` once the object is gone or its slot
/// holds another one.
fn backend_object<T: Clone + PartialEq + 'static>(
    project: ProjectMirror,
    id: ObjectId,
    read: impl Fn(&RailwayGraph) -> Option<T> + 'static,
) -> Signal<Option<T>> {
    create_memo(move |_| {
        if project.generations.with(|generations| generations.current(id)) != id {
            return None;
        }
        project.graph.with(&read)
    })
    .into()
}

/// Close this child window.
fn close_window() {
    leptos::spawn_local(async move {
        crate::tauri_bridge::close_current_window().await;
    });
}

/// Send `ops` as one step and show any failure in `set_error`.
fn commit(ops: Vec<Op>, label: &str, set_error: WriteSignal<Option<String>>) {
    crate::state_sync::dispatch_with(ops, label, move |result| {
        set_error.set(result.err());
    });
}

/// Send `ops` as one step and close the window once it commits; on failure
/// show why and stay open. With no ops the window just closes.
fn commit_and_close(ops: Vec<Op>, label: &str, set_error: WriteSignal<Option<String>>) {
    if ops.is_empty() {
        close_window();
        return;
    }
    crate::state_sync::dispatch_with(ops, label, move |result| match result {
        Ok(_) => close_window(),
        Err(e) => set_error.set(Some(e)),
    });
}

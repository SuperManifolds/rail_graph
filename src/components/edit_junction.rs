use crate::components::native_window::NativeWindow;
use crate::models::{Junctions, RailwayGraph};
use crate::window_protocol::EditJunctionInit;
use leptos::{component, IntoView, ReadSignal, Signal, SignalGet, SignalWithUntracked, view};
use petgraph::stable_graph::NodeIndex;
use railgraph_core::ops::IdGenerations;
use std::rc::Rc;

/// Opens the junction editor window, which saves and deletes through ops
/// itself.
#[component]
pub fn EditJunction(
    editing_junction: ReadSignal<Option<NodeIndex>>,
    on_close: Rc<dyn Fn()>,
    graph: ReadSignal<RailwayGraph>,
    generations: ReadSignal<IdGenerations>,
) -> impl IntoView {
    let is_open = Signal::derive(move || editing_junction.get().is_some());

    view! {
        <NativeWindow
            is_open=is_open
            title=Signal::derive(|| "Edit Junction".to_string())
            on_close=move || on_close()
            window_type="edit-junction"
            init_data=Signal::derive(move || {
                let Some(junction_idx) = editing_junction.get() else {
                    return String::new();
                };
                let junction_name = graph.with_untracked(|graph| {
                    graph
                        .get_junction(junction_idx)
                        .and_then(|j| j.name.clone())
                        .unwrap_or_default()
                });

                serde_json::to_string(&EditJunctionInit {
                    junction_idx: junction_idx.index(),
                    junction_name,
                    node: generations.with_untracked(|generations| generations.node_id(junction_idx)),
                }).unwrap_or_default()
            })
            size=(500, 400)
            position_key="edit-junction"
        />
    }
}

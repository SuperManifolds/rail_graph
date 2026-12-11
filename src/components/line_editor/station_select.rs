use super::EditTarget;
use crate::models::{RouteDirection, StationPosition};
use leptos::{component, view, IntoView, event_target_value};
use petgraph::stable_graph::NodeIndex;
use railgraph_core::ops::{LineOp, RouteEnd};

fn route_end(position: StationPosition) -> RouteEnd {
    match position {
        StationPosition::Start => RouteEnd::Start,
        StationPosition::End => RouteEnd::End,
    }
}

#[component]
pub fn StationSelect(
    available_stations: Vec<(String, NodeIndex)>,
    position: StationPosition,
    route_direction: RouteDirection,
    target: EditTarget,
) -> impl IntoView {

    if available_stations.is_empty() {
        return view! {}.into_view();
    }

    let avail = available_stations.clone();
    let label = match position {
        StationPosition::Start => "+ Add stop at start...",
        StationPosition::End => "+ Add stop at end...",
    };

    view! {
        <div class="add-stop-row">
            <select
                class="station-select"
                on:change=move |ev| {
                    let Ok(idx) = event_target_value(&ev).parse::<usize>() else { return };
                    target.line_op(
                        "Add stop",
                        LineOp::ExtendRoute {
                            line: target.line,
                            direction: route_direction.into(),
                            at: route_end(position),
                            station: target.node_id(NodeIndex::new(idx)),
                        },
                    );
                }
            >
                <option value="">{label}</option>
                {avail.iter().map(|(name, node_idx)| {
                    view! {
                        <option value={node_idx.index().to_string()}>{name.clone()}</option>
                    }
                }).collect::<Vec<_>>()}
            </select>
        </div>
    }.into_view()
}

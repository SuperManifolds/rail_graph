use super::EditTarget;
use crate::models::{RailwayGraph, RouteDirection, Stations};
use leptos::{
    component, create_memo, event_target_value, view, IntoView, ReadSignal, RwSignal, SignalGet,
    SignalGetUntracked, SignalSet, SignalWith, SignalWithUntracked,
};
use railgraph_core::ops::LineOp;

/// Send the op that builds the route between two stations picked by name.
/// Returns false when either name is not a station.
fn create_route(
    target: EditTarget,
    graph: ReadSignal<RailwayGraph>,
    direction: RouteDirection,
    (first_name, second_name): (&str, &str),
) -> bool {
    let Some((from, to)) = graph.with_untracked(|g| {
        Some((
            g.get_station_index(first_name)?,
            g.get_station_index(second_name)?,
        ))
    }) else {
        return false;
    };
    target.line_op(
        "Create route",
        LineOp::CreateRouteBetween {
            line: target.line,
            direction: direction.into(),
            from: target.node_id(from),
            to: target.node_id(to),
        },
    );
    true
}

#[component]
fn NoStationsMessage() -> impl IntoView {
    view! {
        <p class="no-stops">"No stations defined. Create stations in the Infrastructure tab first."</p>
    }
}

#[component]
fn FirstStationSelect(
    all_stations: Vec<String>,
    first_station: RwSignal<Option<String>>,
) -> impl IntoView {
    view! {
        <div class="empty-route-setup">
            <p class="no-stops">"No stops defined for this route yet. Select first stop:"</p>
            <select
                class="station-select"
                on:change=move |ev| {
                    let station_name = event_target_value(&ev);
                    if !station_name.is_empty() {
                        first_station.set(Some(station_name));
                    }
                }
            >
                <option value="">{"Select first stop..."}</option>
                {all_stations.iter().map(|name| {
                    view! {
                        <option value=name.clone()>{name.clone()}</option>
                    }
                }).collect::<Vec<_>>()}
            </select>
        </div>
    }
}

#[component]
fn SecondStationSelect(
    first_name: String,
    all_stations: Vec<String>,
    first_station: RwSignal<Option<String>>,
    route_direction: RwSignal<RouteDirection>,
    graph: ReadSignal<RailwayGraph>,
    target: EditTarget,
) -> impl IntoView {
    let other_stations: Vec<String> = all_stations
        .iter()
        .filter(|name| *name != &first_name)
        .cloned()
        .collect();

    let first_name_for_handler = first_name.clone();
    let handle_selection = move |ev| {
        let second_name = event_target_value(&ev);
        if second_name.is_empty() {
            return;
        }
        let names = (first_name_for_handler.as_str(), second_name.as_str());
        if create_route(target, graph, route_direction.get_untracked(), names) {
            first_station.set(None);
        }
    };

    view! {
        <div class="empty-route-setup">
            <p class="no-stops">"First stop: " {first_name.clone()} ". Select destination:"</p>
            <select
                class="station-select"
                on:change=handle_selection
            >
                <option value="">{"Select destination..."}</option>
                {other_stations.iter().map(|name| {
                    view! {
                        <option value=name.clone()>{name.clone()}</option>
                    }
                }).collect::<Vec<_>>()}
            </select>
            <button
                class="cancel-button"
                on:click=move |_| first_station.set(None)
            >
                "Cancel"
            </button>
        </div>
    }
}

#[component]
pub fn EmptyRouteSetup(
    first_station: RwSignal<Option<String>>,
    route_direction: RwSignal<RouteDirection>,
    graph: ReadSignal<RailwayGraph>,
    target: EditTarget,
) -> impl IntoView {
    // Extract data before the view
    let all_stations = create_memo(move |_| graph.with(RailwayGraph::get_all_station_names));

    view! {
        {move || {
            let stations = all_stations.get();

            if stations.is_empty() {
                view! { <NoStationsMessage /> }.into_view()
            } else {
                let first_selected = first_station.get();

                if let Some(first_name) = first_selected {
                    view! {
                        <SecondStationSelect
                            first_name=first_name
                            all_stations=stations
                            first_station=first_station
                            route_direction=route_direction
                            graph=graph
                            target=target
                        />
                    }.into_view()
                } else {
                    view! {
                        <FirstStationSelect
                            all_stations=stations
                            first_station=first_station
                        />
                    }.into_view()
                }
            }
        }}
    }
}

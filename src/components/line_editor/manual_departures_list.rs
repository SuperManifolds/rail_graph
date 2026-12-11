use super::{EditTarget, ManualDepartureEditor};
use crate::models::{Line, ManualDeparture, RailwayGraph, Stations};
use leptos::{
    component, create_memo, view, For, IntoView, ReadSignal, Signal, SignalGet, SignalWith,
};
use std::collections::HashMap;
use railgraph_core::ops::ScheduleOp;

#[component]
pub fn ManualDeparturesList(
    edited_line: Signal<Option<Line>>,
    graph: ReadSignal<RailwayGraph>,
    target: EditTarget,
) -> impl IntoView {
    // Derive station names from current line using get_station_path, once per change
    let station_names: Signal<Vec<String>> = create_memo(move |_| {
        let Some(line) = edited_line.get() else {
            return Vec::new();
        };

        graph.with(|current_graph| {
            line.get_station_path(current_graph)
                .iter()
                .filter_map(|&node_idx| current_graph.get_station_name(node_idx).map(String::from))
                .collect()
        })
    })
    .into();

    // One lookup table per change, so each editor finds its departure in O(1)
    let departures_by_id = create_memo(move |_| {
        edited_line.with(|line| {
            line.iter()
                .flat_map(|l| &l.manual_departures)
                .map(|d| (d.id, d.clone()))
                .collect::<HashMap<_, _>>()
        })
    });

    view! {
        <div class="form-group">
            <label>"Manual Departures"</label>
            <div class="manual-departures-list">
                <For
                    each=move || {
                        edited_line.get()
                            .map(|line| line.manual_departures)
                            .unwrap_or_default()
                    }
                    key=|departure| departure.id
                    children=move |initial: ManualDeparture| {
                        let departure_id = initial.id;
                        let departure = Signal::derive(move || {
                            departures_by_id
                                .with(|departures| departures.get(&departure_id).cloned())
                                .unwrap_or_else(|| initial.clone())
                        });
                        view! {
                            <ManualDepartureEditor
                                departure=departure
                                station_names=station_names
                                graph=graph
                                target=target
                            />
                        }
                    }
                />
            </div>
            <button
                class="add-departure"
                on:click=move |_| {
                    target.schedule_op(
                        "Add departure",
                        ScheduleOp::AddManualDeparture { line: target.line, time_s: None },
                    );
                }
            >
                "+ Add Departure"
            </button>
        </div>
    }
}

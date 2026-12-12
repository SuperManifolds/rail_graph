use super::EditTarget;
use crate::components::{
    days_of_week_selector::DaysOfWeekSelector, duration_input::OptionalDurationInput,
    time_input::TimeInput,
};
use crate::constants::BASE_MIDNIGHT;
use crate::models::{DaysOfWeek, ManualDeparture, RailwayGraph, Stations};
use chrono::Timelike;
use leptos::{
    component, event_target_value, view, IntoView, ReadSignal, Signal, SignalGet,
    SignalGetUntracked, SignalWith, SignalWithUntracked,
};
use railgraph_core::ops::{day_names, ManualDepartureField, ScheduleOp};

fn update(target: EditTarget, departure: Signal<ManualDeparture>, field: ManualDepartureField) {
    target.schedule_op(
        "Edit departure",
        ScheduleOp::UpdateManualDeparture {
            line: target.line,
            departure: departure.get_untracked().id.to_string(),
            field,
        },
    );
}

/// The station field for the station picked by name, or `None` when the
/// name is not a station.
fn station_field(
    target: EditTarget,
    graph: ReadSignal<RailwayGraph>,
    name: &str,
    field: fn(railgraph_core::ops::ObjectId) -> ManualDepartureField,
) -> Option<ManualDepartureField> {
    let index = graph.with_untracked(|g| g.get_station_index(name))?;
    Some(field(target.node_id(index)))
}

/// The repeat-until field for the text in the input: empty clears it, an
/// unreadable time changes nothing.
fn repeat_until_field(text: &str) -> Option<ManualDepartureField> {
    if text.is_empty() {
        return Some(ManualDepartureField::RepeatUntilS(None));
    }
    let time = crate::time::parse_time_hms(text).ok()?;
    let seconds = i64::from(time.num_seconds_from_midnight());
    Some(ManualDepartureField::RepeatUntilS(Some(seconds)))
}

/// One `<select>` of the stations on the line, with the departure's station
/// selected.
#[component]
fn StationPicker(
    station_names: Signal<Vec<String>>,
    graph: ReadSignal<RailwayGraph>,
    selected: Signal<petgraph::stable_graph::NodeIndex>,
    on_pick: impl Fn(String) + 'static,
) -> impl IntoView {
    view! {
        <select
            class="station-input"
            on:change=move |ev| on_pick(event_target_value(&ev))
        >
            {move || station_names.get().into_iter().map(|name| {
                let is_selected = graph.with(|g| {
                    g.get_station_name(selected.get()).is_some_and(|n| n == name.as_str())
                });
                view! {
                    <option value=name.clone() selected=is_selected>
                        {name.clone()}
                    </option>
                }
            }).collect::<Vec<_>>()}
        </select>
    }
}

/// Remove the departure from its line.
fn remove(target: EditTarget, departure: Signal<ManualDeparture>) {
    target.schedule_op(
        "Remove departure",
        ScheduleOp::RemoveManualDeparture {
            line: target.line,
            departure: departure.get_untracked().id.to_string(),
        },
    );
}

/// The departure's time, stations, remove button and days.
#[component]
fn DepartureTimeRow(
    departure: Signal<ManualDeparture>,
    station_names: Signal<Vec<String>>,
    graph: ReadSignal<RailwayGraph>,
    target: EditTarget,
) -> impl IntoView {
    view! {
        <div class="departure-time-row">
            <TimeInput
                label=""
                value=Signal::derive(move || departure.get().time)
                default_time="08:00"
                on_change=Box::new(move |time| {
                    let seconds = (time - BASE_MIDNIGHT).num_seconds();
                    update(target, departure, ManualDepartureField::TimeS(seconds));
                })
            />
            <StationPicker
                station_names=station_names
                graph=graph
                selected=Signal::derive(move || departure.with(|d| d.from_station))
                on_pick=move |name| {
                    if let Some(field) = station_field(target, graph, &name, ManualDepartureField::FromStation) {
                        update(target, departure, field);
                    }
                }
            />
            <span class="arrow">"→"</span>
            <StationPicker
                station_names=station_names
                graph=graph
                selected=Signal::derive(move || departure.with(|d| d.to_station))
                on_pick=move |name| {
                    if let Some(field) = station_field(target, graph, &name, ManualDepartureField::ToStation) {
                        update(target, departure, field);
                    }
                }
            />
            <button class="remove-departure" on:click=move |_| remove(target, departure)>
                "×"
            </button>
            <DaysOfWeekSelector
                days_of_week=Signal::derive(move || departure.get().days_of_week)
                set_days_of_week=move |days: DaysOfWeek| {
                    update(target, departure, ManualDepartureField::DaysOfWeek(day_names(days)));
                }
            />
        </div>
    }
}

/// The departure's train number and repeat interval and end.
#[component]
fn TrainRepeatRow(departure: Signal<ManualDeparture>, target: EditTarget) -> impl IntoView {
    view! {
        <div class="train-repeat-row">
            <div class="form-group">
                <label>"Train Number (optional)"</label>
                <input
                    type="text"
                    class="train-number-input"
                    placeholder="Auto-generated if empty"
                    value=move || departure.get().train_number.unwrap_or_default()
                    on:input=move |ev| {
                        let value = event_target_value(&ev);
                        let train_number = if value.is_empty() { None } else { Some(value) };
                        update(target, departure, ManualDepartureField::TrainNumber(train_number));
                    }
                />
            </div>
            <div class="form-group">
                <label>"Repeat every"</label>
                <OptionalDurationInput
                    duration=Signal::derive(move || departure.get().repeat_interval)
                    on_change=move |duration| {
                        let seconds = duration.map(|d: chrono::Duration| d.num_seconds());
                        update(target, departure, ManualDepartureField::RepeatIntervalS(seconds));
                    }
                />
            </div>
            <div class="form-group">
                <label>"Until (optional)"</label>
                <input
                    type="text"
                    class="time-input"
                    placeholder="End of day"
                    prop:value=move || {
                        departure.get().repeat_until
                            .map_or(String::new(), |dt| dt.format("%H:%M:%S").to_string())
                    }
                    on:change=move |ev| {
                        if let Some(field) = repeat_until_field(&event_target_value(&ev)) {
                            update(target, departure, field);
                        }
                    }
                />
            </div>
        </div>
    }
}

#[component]
pub fn ManualDepartureEditor(
    departure: Signal<ManualDeparture>,
    station_names: Signal<Vec<String>>,
    graph: ReadSignal<RailwayGraph>,
    target: EditTarget,
) -> impl IntoView {
    view! {
        <div class="manual-departure-item">
            <DepartureTimeRow
                departure=departure
                station_names=station_names
                graph=graph
                target=target
            />
            <TrainRepeatRow departure=departure target=target />
        </div>
    }
}

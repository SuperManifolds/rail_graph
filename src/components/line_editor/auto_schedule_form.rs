use super::EditTarget;
use crate::components::{
    days_of_week_selector::DaysOfWeekSelector, duration_input::DurationInput, time_input::TimeInput,
};
use crate::constants::BASE_MIDNIGHT;
use crate::models::{DaysOfWeek, Line};
use chrono::NaiveDateTime;
use leptos::{component, event_target_value, view, IntoView, Signal, SignalGet};
use railgraph_core::ops::{day_names, AutoScheduleField, ScheduleOp};

fn set_auto(target: EditTarget, field: AutoScheduleField) {
    target.schedule_op(
        "Edit auto schedule",
        ScheduleOp::SetAutoSchedule {
            line: target.line,
            field,
        },
    );
}

/// A time-of-day field setter for a [`TimeInput`].
fn time_setter(
    target: EditTarget,
    field: fn(i64) -> AutoScheduleField,
) -> Box<dyn Fn(NaiveDateTime)> {
    Box::new(move |time| set_auto(target, field((time - BASE_MIDNIGHT).num_seconds())))
}

#[component]
#[allow(clippy::too_many_lines)]
pub fn AutoScheduleForm(edited_line: Signal<Option<Line>>, target: EditTarget) -> impl IntoView {
    let offsets_locked =
        Signal::derive(move || edited_line.get().is_some_and(|l| l.sync_departure_offsets));

    view! {
        <div class="form-group">
            <label>"Train Number Format"</label>
            <input
                type="text"
                class="train-number-format-input"
                placeholder="e.g., {line} {seq:04}"
                value=move || edited_line.get().map(|l| l.auto_train_number_format).unwrap_or_default()
                on:input=move |ev| {
                    set_auto(target, AutoScheduleField::TrainNumberFormat(event_target_value(&ev)));
                }
            />
            <small class="help-text">"Format: {line} for line ID, {seq:04} for sequence number"</small>
        </div>

        <div class="form-group">
            <label>"Operating days"</label>
            <DaysOfWeekSelector
                days_of_week=Signal::derive(move || edited_line.get().map(|l| l.days_of_week).unwrap_or_default())
                set_days_of_week=move |days: DaysOfWeek| {
                    set_auto(target, AutoScheduleField::DaysOfWeek(day_names(days)));
                }
            />
        </div>

        <div class="form-group">
            <label>"Frequency"</label>
            <DurationInput
                duration=Signal::derive(move || edited_line.get().map(|l| l.frequency).unwrap_or_default())
                on_change=move |frequency: chrono::Duration| {
                    set_auto(target, AutoScheduleField::FrequencyS(frequency.num_seconds()));
                }
            />
        </div>

        <div class="time-fields-row">
            <div class="form-group">
                <label>"First Departure"</label>
                <TimeInput
                    label=""
                    value=Signal::derive(move || edited_line.get().map(|l| l.first_departure).unwrap_or_default())
                    default_time="05:00"
                    on_change=time_setter(target, AutoScheduleField::FirstDepartureS)
                />
            </div>

            <button
                class=move || if offsets_locked.get() { "sync-toggle active" } else { "sync-toggle" }
                on:click=move |_| {
                    set_auto(target, AutoScheduleField::SyncDepartureOffsets(!offsets_locked.get()));
                }
                title=move || if offsets_locked.get() {
                    "Unlock departure offset (times change independently)"
                } else {
                    "Lock departure offset (times change together)"
                }
            >
                <i class=move || if offsets_locked.get() {
                    "fa-solid fa-lock"
                } else {
                    "fa-solid fa-unlock"
                }></i>
            </button>

            <div class="form-group">
                <label>"Return First Departure"</label>
                <TimeInput
                    label=""
                    value=Signal::derive(move || edited_line.get().map(|l| l.return_first_departure).unwrap_or_default())
                    default_time="06:00"
                    on_change=time_setter(target, AutoScheduleField::ReturnFirstDepartureS)
                />
            </div>
        </div>

        <div class="time-fields-row">
            <div class="form-group">
                <label>"Last Departure Before"</label>
                <TimeInput
                    label=""
                    value=Signal::derive(move || edited_line.get().map(|l| l.last_departure).unwrap_or_default())
                    default_time="22:00"
                    on_change=time_setter(target, AutoScheduleField::LastDepartureS)
                    show_next_day_indicator=Signal::derive(move || {
                        edited_line.get().is_some_and(|l| l.last_departure.time() < l.first_departure.time())
                    })
                />
            </div>

            <div class="sync-toggle-placeholder"></div>

            <div class="form-group">
                <label>"Return Last Departure Before"</label>
                <TimeInput
                    label=""
                    value=Signal::derive(move || edited_line.get().map(|l| l.return_last_departure).unwrap_or_default())
                    default_time="22:00"
                    on_change=time_setter(target, AutoScheduleField::ReturnLastDepartureS)
                    show_next_day_indicator=Signal::derive(move || {
                        edited_line.get().is_some_and(|l| l.return_last_departure.time() < l.return_first_departure.time())
                    })
                />
            </div>
        </div>
    }
}

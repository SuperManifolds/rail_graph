use super::stop_row::calculate_cumulative_seconds;
use crate::components::{duration_input::OptionalDurationInput, time_input::TimeInput};
use crate::constants::BASE_MIDNIGHT;
use super::EditTarget;
use crate::models::{Line, RouteDirection};
use crate::time::format_duration_hms;
use chrono::Duration;
use leptos::{component, view, IntoView, Show, Signal, SignalGet};
use railgraph_core::ops::LineOp;

#[derive(Clone, Copy, PartialEq)]
pub enum TimeDisplayMode {
    Difference, // Time between consecutive stops
    Absolute,   // Cumulative time from start
}

fn format_cumulative_time(cumulative_seconds: i64) -> String {
    let hours = cumulative_seconds / 3600;
    let minutes = (cumulative_seconds % 3600) / 60;
    let seconds = cumulative_seconds % 60;
    format!("(Σ {hours:02}:{minutes:02}:{seconds:02})")
}

fn set_segment_duration(
    target: EditTarget,
    route_direction: RouteDirection,
    segment: usize,
    duration: Option<Duration>,
) {
    target.line_op(
        "Set travel time",
        LineOp::SetSegmentDuration {
            line: target.line,
            direction: route_direction.into(),
            segment,
            duration_s: duration.map(|d| d.num_seconds()),
        },
    );
}

fn set_cumulative_time(target: EditTarget, route_direction: RouteDirection, stop: usize, time_s: i64) {
    target.line_op(
        "Set time from start",
        LineOp::SetCumulativeTime {
            line: target.line,
            direction: route_direction.into(),
            stop,
            time_s,
        },
    );
}

#[component]
pub fn TimeColumn(
    time_mode: TimeDisplayMode,
    index: usize,
    route_direction: RouteDirection,
    edited_line: Signal<Option<Line>>,
    target: EditTarget,
) -> impl IntoView {
    use leptos::SignalWith;

    // Compute all values reactively from edited_line
    let segment_duration = Signal::derive(move || {
        edited_line.with(|line| {
            line.as_ref().and_then(|l| {
                let route = match route_direction {
                    RouteDirection::Forward => &l.forward_route,
                    RouteDirection::Return => &l.return_route,
                };

                let display_durations: Vec<Option<Duration>> =
                    if matches!(route_direction, RouteDirection::Return) && l.sync_routes {
                        l.get_return_display_durations()
                    } else {
                        route.iter().map(|s| s.duration).collect()
                    };

                display_durations.get(index).copied().flatten()
            })
        })
    });

    let cumulative_seconds = Signal::derive(move || {
        edited_line.with(|line| {
            line.as_ref().map_or(0, |l| {
                let route = match route_direction {
                    RouteDirection::Forward => &l.forward_route,
                    RouteDirection::Return => &l.return_route,
                };

                let display_durations: Vec<Option<Duration>> =
                    if matches!(route_direction, RouteDirection::Return) && l.sync_routes {
                        l.get_return_display_durations()
                    } else {
                        route.iter().map(|s| s.duration).collect()
                    };

                calculate_cumulative_seconds(&display_durations, route, index)
            })
        })
    });

    let sync_routes = Signal::derive(move || {
        edited_line.with(|line| line.as_ref().is_some_and(|l| l.sync_routes))
    });

    // Disable return route time inputs when sync is enabled (times calculated from forward route)
    let is_disabled = Signal::derive(move || {
        matches!(route_direction, RouteDirection::Return) && sync_routes.get()
    });

    match time_mode {
        TimeDisplayMode::Difference => {
            view! {
                <div class="time-input-with-preview">
                    <Show
                        when=move || is_disabled.get()
                        fallback=move || view! {
                            <OptionalDurationInput
                                duration=segment_duration
                                on_change=move |new_duration| {
                                    set_segment_duration(target, route_direction, index, new_duration);
                                }
                            />
                        }
                    >
                        {move || {
                            let display_text = segment_duration.get()
                                .map_or_else(|| "—".to_string(), format_duration_hms);
                            view! {
                                <span class="travel-time disabled" title="Time calculated from forward route">{display_text}</span>
                            }
                        }}
                    </Show>
                    <span class="cumulative-preview">{move || format_cumulative_time(cumulative_seconds.get())}</span>
                </div>
            }.into_view()
        }
        TimeDisplayMode::Absolute => {
            if index > 0 {
                view! {
                    <Show
                        when=move || is_disabled.get()
                        fallback=move || {
                            let cumulative_time_signal = Signal::derive(move || BASE_MIDNIGHT + Duration::seconds(cumulative_seconds.get()));
                            view! {
                                <TimeInput
                                    label=""
                                    value=cumulative_time_signal
                                    default_time="00:00:00"
                                    on_change=Box::new(move |new_time| {
                                        let time_s = (new_time - BASE_MIDNIGHT).num_seconds();
                                        set_cumulative_time(target, route_direction, index, time_s);
                                    })
                                />
                            }
                        }
                    >
                        {move || {
                            let cum_secs = cumulative_seconds.get();
                            let display_text = {
                                let hours = cum_secs / 3600;
                                let minutes = (cum_secs % 3600) / 60;
                                let seconds = cum_secs % 60;
                                format!("{hours:02}:{minutes:02}:{seconds:02}")
                            };
                            view! {
                                <span class="travel-time disabled" title="Time calculated from forward route">{display_text}</span>
                            }
                        }}
                    </Show>
                }.into_view()
            } else {
                view! { <span class="travel-time">"00:00:00"</span> }.into_view()
            }
        }
    }
}

use super::EditTarget;
use crate::components::duration_input::DurationInput;
use crate::models::{Line, RouteDirection};
use chrono::Duration;
use leptos::{component, view, IntoView, Signal, SignalWith};
use railgraph_core::ops::LineOp;

fn set_wait_time(target: EditTarget, route_direction: RouteDirection, stop: usize, wait: Duration) {
    target.line_op(
        "Set wait time",
        LineOp::SetWaitTime {
            line: target.line,
            direction: route_direction.into(),
            stop,
            wait_s: wait.num_seconds(),
        },
    );
}

#[component]
pub fn WaitTimeColumn(
    index: usize,
    #[prop(optional)] wait_duration: Option<Duration>,
    route_direction: RouteDirection,
    edited_line: Signal<Option<Line>>,
    target: EditTarget,
    is_junction: bool,
    is_first: bool,
) -> impl IntoView {
    if is_junction {
        // Junctions never have wait time - show placeholder
        return view! { <span class="track-placeholder">"-"</span> }.into_view();
    }

    // Compute wait_duration reactively from edited_line
    #[allow(clippy::excessive_nesting)]
    let wait_duration_signal = Signal::derive(move || {
        edited_line.with(|line| {
            line.as_ref()
                .map_or(wait_duration.unwrap_or(Duration::zero()), |l| {
                    if is_first {
                        match route_direction {
                            RouteDirection::Forward => l.first_stop_wait_time,
                            RouteDirection::Return => l.return_first_stop_wait_time,
                        }
                    } else {
                        let route = match route_direction {
                            RouteDirection::Forward => &l.forward_route,
                            RouteDirection::Return => &l.return_route,
                        };
                        if index > 0 && index - 1 < route.len() {
                            route[index - 1].wait_time
                        } else {
                            Duration::zero()
                        }
                    }
                })
        })
    });

    view! {
        <DurationInput
            duration=wait_duration_signal
            on_change=move |new_wait_time| {
                set_wait_time(target, route_direction, index, new_wait_time);
            }
        />
    }
    .into_view()
}

use leptos::{component, create_node_ref, create_signal, IntoView, ReadSignal, Signal, SignalGet, SignalSet, SignalUpdate, view, SignalWithUntracked};
use leptos::leptos_dom::helpers::window_event_listener;
use leptos_use::{use_infinite_scroll_with_options, UseInfiniteScrollOptions};
use wasm_bindgen::JsCast;
use crate::conflict::Conflict;
use crate::time::time_to_fraction;
use crate::models::{RailwayGraph, Node, Stations};
use railgraph_core::ui_actions::UiAction;

const CONFLICTS_PER_PAGE: usize = 50;

/// Where the graph view shows `conflict`: its time as a fraction of the time
/// axis, and its position between station rows (display indices of
/// `station_idx_map`). `None` when a station is not in the view.
#[must_use]
pub fn conflict_target(
    conflict: &Conflict,
    station_idx_map: &std::collections::HashMap<usize, usize>,
) -> Option<(f64, f64)> {
    let Some(&display_idx1) = station_idx_map.get(&conflict.station1_idx) else {
        #[cfg(debug_assertions)]
        leptos::logging::warn!(
            "Conflict station1_idx {} not found in index map for conflict: {} at {}",
            conflict.station1_idx, conflict.journey1_id, conflict.time
        );
        return None;
    };
    let Some(&display_idx2) = station_idx_map.get(&conflict.station2_idx) else {
        #[cfg(debug_assertions)]
        leptos::logging::warn!(
            "Conflict station2_idx {} not found in index map for conflict: {} at {}",
            conflict.station2_idx, conflict.journey1_id, conflict.time
        );
        return None;
    };
    // Handle bidirectional travel by using min/max to ensure valid range
    let (min_idx, max_idx) = (display_idx1.min(display_idx2), display_idx1.max(display_idx2));
    #[allow(clippy::cast_precision_loss)]
    let station_position = min_idx as f64 + (conflict.position * (max_idx as f64 - min_idx as f64));
    Some((time_to_fraction(conflict.time), station_position))
}

/// Show the next page of conflicts.
fn show_more(set_displayed_count: leptos::WriteSignal<usize>, conflicts: Signal<Vec<Conflict>>) {
    set_displayed_count.update(|count| {
        let total = conflicts.with_untracked(Vec::len);
        *count = (*count + CONFLICTS_PER_PAGE).min(total);
    });
}

#[component]
fn ErrorListPopover(
    conflicts: Signal<Vec<Conflict>>,
    on_conflict_click: impl Fn(f64, f64) + 'static + Copy,
    nodes: Signal<Vec<(petgraph::stable_graph::NodeIndex, Node)>>,
    station_idx_map: leptos::Memo<std::collections::HashMap<usize, usize>>,
) -> impl IntoView {
    let scroll_container_ref = create_node_ref::<leptos::html::Div>();
    let (displayed_count, set_displayed_count) = create_signal(CONFLICTS_PER_PAGE);

    // Set up infinite scroll
    let _ = use_infinite_scroll_with_options(
        scroll_container_ref,
        move |_| async move {
            // Load more conflicts when scrolling to bottom
            show_more(set_displayed_count, conflicts);
        },
        UseInfiniteScrollOptions::default()
            .distance(10.0)
    );

    crate::ui_dispatch::subscribe(move |action| {
        if matches!(action, UiAction::LoadMoreConflicts) {
            show_more(set_displayed_count, conflicts);
        }
    });

    view! {
        <div class="error-list-popover">
            <div class="error-list-content" node_ref=scroll_container_ref>
                {move || {
                    let current_conflicts = conflicts.get();
                    let total_count = current_conflicts.len();

                    if total_count == 0 {
                        view! {
                            <p class="no-errors">"No conflicts detected"</p>
                        }.into_view()
                    } else {
                        let display_count = displayed_count.get();
                        let visible_conflicts = current_conflicts.into_iter().take(display_count);

                        view! {
                            <div class="error-items">
                                {
                                    let current_nodes = nodes.get();
                                    let idx_map = station_idx_map.get();
                                    visible_conflicts.filter_map(|conflict| {
                                        let conflict_type_text = conflict.type_name();

                                        let (time_fraction, station_position) = conflict_target(&conflict, &idx_map)?;
                                        let display_idx1 = idx_map.get(&conflict.station1_idx).copied()?;
                                        let display_idx2 = idx_map.get(&conflict.station2_idx).copied()?;

                                        // Get node names
                                        let station1_name = current_nodes.get(display_idx1)
                                            .map_or_else(|| "Unknown".to_string(), |(_, n)| n.display_name().clone());
                                        let station2_name = current_nodes.get(display_idx2)
                                            .map_or_else(|| "Unknown".to_string(), |(_, n)| n.display_name().clone());

                                        let conflict_message = if conflict.conflict_type == crate::conflict::ConflictType::PlatformViolation {
                                            // Look up platform name directly from nodes to avoid expensive graph traversal
                                            let platform_name = conflict.platform_idx.and_then(|idx| {
                                                current_nodes.get(display_idx1)
                                                    .and_then(|(_, n)| n.as_station())
                                                    .and_then(|s| s.platforms.get(idx))
                                                    .map(|p| p.name.as_str())
                                            }).unwrap_or("?");
                                            conflict.format_platform_message(&station1_name, platform_name)
                                        } else {
                                            conflict.format_message(&station1_name, &station2_name)
                                        };

                                        Some(view! {
                                            <div
                                                class="error-item clickable"
                                                on:click=move |_| {
                                                    on_conflict_click(time_fraction, station_position);
                                                }
                                            >
                                                <div class="error-item-header">
                                                    <i class="fa-solid fa-triangle-exclamation"></i>
                                                    <span class="error-type">{conflict_type_text}</span>
                                                </div>
                                                <div class="error-item-details">
                                                    <div class="error-detail">
                                                        <span class="value">{conflict_message}</span>
                                                    </div>
                                                    <div class="error-detail">
                                                        <span class="value">{conflict.time.format("%H:%M:%S").to_string()}</span>
                                                    </div>
                                                </div>
                                            </div>
                                        })
                                    }).collect::<Vec<_>>()
                                }
                            </div>
                            {
                                if display_count < total_count {
                                    view! {
                                        <div class="scroll-status">
                                            "Showing " {display_count} " of " {total_count} " conflicts (scroll for more)"
                                        </div>
                                    }.into_view()
                                } else {
                                    view! {}.into_view()
                                }
                            }
                        }.into_view()
                    }
                }}
            </div>
        </div>
    }
}

#[component]
pub fn ErrorList(
    conflicts: Signal<Vec<Conflict>>,
    on_conflict_click: impl Fn(f64, f64) + 'static + Copy,
    graph: ReadSignal<RailwayGraph>,
    station_idx_map: leptos::Memo<std::collections::HashMap<usize, usize>>,
    is_calculating: Option<ReadSignal<bool>>,
) -> impl IntoView {
    let (is_open, set_is_open) = create_signal(false);

    let toggle_popover = move |_| {
        set_is_open.update(|open| *open = !*open);
    };

    let conflict_count = move || conflicts.get().len();
    let has_errors = move || conflict_count() > 0;
    let calculating = move || is_calculating.is_some_and(|s| s.get());

    crate::ui_dispatch::subscribe(move |action| {
        if matches!(action, UiAction::OpenConflictList) {
            set_is_open.set(true);
        }
    });

    // Close when clicking outside
    let container_ref = create_node_ref::<leptos::html::Div>();

    window_event_listener(leptos::ev::click, move |ev| {
        // Use try_get to avoid panic if signal is disposed
        if is_open.try_get() != Some(true) {
            return;
        }
        let Some(container) = container_ref.get() else {
            return;
        };
        let target = ev.target();
        let Some(target_element) = target.and_then(|t| t.dyn_into::<web_sys::Element>().ok()) else {
            return;
        };
        if !container.contains(Some(&target_element)) {
            set_is_open.set(false);
        }
    });

    view! {
        <div class="error-list-container" node_ref=container_ref>
            {move || {
                if calculating() {
                    view! {
                        <div class="error-list-button calculating">
                            <div class="conflict-spinner"></div>
                        </div>
                    }.into_view()
                } else if has_errors() {
                    view! {
                        <button
                            class="error-list-button has-errors"
                            on:click=toggle_popover
                        >
                            <i class="fa-solid fa-triangle-exclamation"></i>
                            <span class="error-count">{conflict_count()}</span>
                            <span class="error-label">" Conflicts"</span>
                        </button>
                    }.into_view()
                } else {
                    view! {}.into_view()
                }
            }}

            {move || {
                if is_open.get() {
                    // Get nodes once when opening dialog to avoid repeated expensive calls
                    let all_nodes = graph.get().get_all_nodes_ordered();
                    let nodes_signal = Signal::derive(move || all_nodes.clone());
                    view! {
                        <ErrorListPopover
                            conflicts=conflicts
                            on_conflict_click=on_conflict_click
                            nodes=nodes_signal
                            station_idx_map=station_idx_map
                        />
                    }.into_view()
                } else {
                    view! {}.into_view()
                }
            }}
        </div>
    }
}

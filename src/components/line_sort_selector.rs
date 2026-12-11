use leptos::{component, view, IntoView, ReadSignal, SignalWith};
use crate::models::{LineSortMode, ProjectSettings};
use railgraph_core::ops::{Op, SettingsOp};

fn set_sort_mode(mode: LineSortMode) {
    crate::state_sync::dispatch(vec![Op::Settings(SettingsOp::SetLineSortMode { mode })], "Sort lines");
}

#[component]
#[must_use]
pub fn LineSortSelector(settings: ReadSignal<ProjectSettings>) -> impl IntoView {
    view! {
        <div class="sort-mode-selector">
            <button
                class=move || if settings.with(|s| s.line_sort_mode == LineSortMode::AddedOrder) { "active" } else { "" }
                on:click=move |_| {
                    set_sort_mode(LineSortMode::AddedOrder);
                }
                title="Added Order"
            >
                <i class="fa-solid fa-list-ol"></i>
            </button>
            <button
                class=move || if settings.with(|s| s.line_sort_mode == LineSortMode::Alphabetical) { "active" } else { "" }
                on:click=move |_| {
                    set_sort_mode(LineSortMode::Alphabetical);
                }
                title="Alphabetical"
            >
                <i class="fa-solid fa-arrow-down-a-z"></i>
            </button>
            <button
                class=move || if settings.with(|s| s.line_sort_mode == LineSortMode::Manual) { "active" } else { "" }
                on:click=move |_| {
                    set_sort_mode(LineSortMode::Manual);
                }
                title="Manual"
            >
                <i class="fa-solid fa-grip-vertical"></i>
            </button>
        </div>
    }
}

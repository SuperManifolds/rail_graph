use leptos::{component, view, IntoView, ReadSignal, SignalGet, SignalGetUntracked, Callback, Signal, Show};
use crate::components::button::Button;
use railgraph_core::ui_actions::UiAction;
pub use railgraph_core::ui_actions::EditMode;

/// Check if line view feature is enabled via localStorage
fn is_line_view_enabled() -> bool {
    web_sys::window()
        .and_then(|w| w.local_storage().ok().flatten())
        .and_then(|storage| storage.get_item("enable_line_view").ok().flatten())
        .is_some()
}

/// Turn `mode` on, or off when it is on.
fn toggle_edit_mode(edit_mode: ReadSignal<EditMode>, mode: EditMode) {
    let mode = if edit_mode.get_untracked() == mode { EditMode::None } else { mode };
    crate::ui_dispatch::run(UiAction::SetEditMode { mode });
}

#[component]
pub fn InfrastructureToolbar(
    auto_layout_enabled: Signal<bool>,
    toggle_auto_layout: impl Fn(()) + 'static,
    show_lines: ReadSignal<bool>,
    edit_mode: ReadSignal<EditMode>,
) -> impl IntoView {
    view! {
        <div class="infrastructure-toolbar">
            <button
                class=move || if auto_layout_enabled.get() { "toolbar-button active" } else { "toolbar-button" }
                on:click=move |_| toggle_auto_layout(())
            >
                <i class="fa-solid fa-diagram-project"></i>
                {move || if auto_layout_enabled.get() { " Auto Layout: On" } else { " Auto Layout: Off" }}
            </button>
            <Show when=is_line_view_enabled>
                <button
                    class=move || if show_lines.get() { "toolbar-button active" } else { "toolbar-button" }
                    on:click=move |_| crate::ui_dispatch::run(UiAction::SetShowLines { show: !show_lines.get_untracked() })
                >
                    <i class="fa-solid fa-route"></i>
                    {move || if show_lines.get() { " Show Lines: On" } else { " Show Lines: Off" }}
                </button>
            </Show>
            <Button
                class="toolbar-button"
                on_click=Callback::new(move |_| crate::ui_dispatch::run(UiAction::OpenAddStation))
                shortcut_id="add_station"
                title="Add Station"
            >
                <i class="fa-solid fa-circle-plus"></i>
                " Add Station"
            </Button>
            <Button
                class="toolbar-button"
                active=Signal::derive(move || edit_mode.get() == EditMode::AddingTrack)
                on_click=Callback::new(move |_| toggle_edit_mode(edit_mode, EditMode::AddingTrack))
                shortcut_id="add_track"
                title="Add Track"
            >
                <i class="fa-solid fa-link"></i>
                " Add Track"
            </Button>
            <Button
                class="toolbar-button"
                active=Signal::derive(move || edit_mode.get() == EditMode::AddingJunction)
                on_click=Callback::new(move |_| toggle_edit_mode(edit_mode, EditMode::AddingJunction))
                shortcut_id="add_junction"
                title="Add Junction"
            >
                <i class="fa-solid fa-diamond"></i>
                " Add Junction"
            </Button>
            <Button
                class="toolbar-button"
                active=Signal::derive(move || edit_mode.get() == EditMode::CreatingView)
                on_click=Callback::new(move |_| toggle_edit_mode(edit_mode, EditMode::CreatingView))
                shortcut_id="create_view"
                title="Create View"
            >
                <i class="fa-solid fa-eye"></i>
                " Create View"
            </Button>
        </div>
    }
}

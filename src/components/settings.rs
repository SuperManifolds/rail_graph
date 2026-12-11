use crate::components::button::Button;
use crate::components::native_window::NativeWindow;
use leptos::{component, create_signal, view, IntoView, Signal, SignalGet, SignalSet};
use railgraph_core::ui_actions::UiAction;

#[component]
pub fn Settings(
    #[prop(optional)] on_open_changelog: Option<impl Fn() + 'static + Copy>,
) -> impl IntoView {
    let (is_open, set_is_open) = create_signal(false);
    let _ = on_open_changelog;
    crate::ui_dispatch::subscribe(move |action| {
        if matches!(action, UiAction::OpenSettings) {
            set_is_open.set(true);
        }
    });

    view! {
        <Button
            class="import-button"
            on_click=leptos::Callback::new(move |_| crate::ui_dispatch::run(UiAction::OpenSettings))
            shortcut_id="open_settings"
            title="Project Settings"
        >
            <i class="fa-solid fa-cog"></i>
        </Button>

        <NativeWindow
            is_open=Signal::derive(move || is_open.get())
            title=Signal::derive(|| "Settings".to_string())
            on_close=move || set_is_open.set(false)
            window_type="settings"
            init_data=Signal::derive(String::new)
            size=(600, 500)
            position_key="settings"
        />
    }
}

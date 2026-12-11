use crate::components::native_window::NativeWindow;
use crate::models::Project;
use crate::window_protocol::{ProjectManagerInit, ProjectManagerResult};
use leptos::{component, view, IntoView, Signal, SignalGet, SignalWith};

#[component]
pub fn ProjectManager(
    is_open: Signal<bool>,
    on_close: impl Fn() + 'static + Clone,
    current_project: Signal<Project>,
) -> impl IntoView {
    let on_close_for_window = on_close.clone();
    let on_close_for_result = on_close.clone();

    let result_handler: Box<dyn Fn(String)> = Box::new(move |json: String| {
        match serde_json::from_str::<ProjectManagerResult>(&json) {
            Ok(ProjectManagerResult::Opened) => {}
            Err(e) => {
                leptos::logging::error!("Failed to parse ProjectManagerResult: {}", e);
            }
        }
        on_close_for_result();
    });
    view! {
        <NativeWindow
            is_open=is_open
            title=Signal::derive(|| "Projects".to_string())
            on_close=move || on_close_for_window()
            window_type="project-manager"
            init_data=Signal::derive(move || {
                if !is_open.get() {
                    return String::new();
                }
                serde_json::to_string(&ProjectManagerInit {
                    current_project_id: current_project.with(|p| p.metadata.id.clone()),
                }).unwrap_or_default()
            })
            on_result=result_handler
            size=(800, 600)
            position_key="project-manager"
        />
    }
}

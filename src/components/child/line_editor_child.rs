use crate::components::line_editor::{
    EditTarget, GeneralTab, ScheduleTab, StopsTab, TimeDisplayMode,
};
use crate::components::tab_view::{Tab, TabView};
use crate::models::{Line, RouteDirection};
use crate::window_protocol::LineEditorInit;
use leptos::{
    component, create_memo, create_rw_signal, store_value, view, IntoView, Show, Signal, SignalGet,
    SignalWith,
};
use railgraph_core::ops::ObjectId;

/// The line editor window. It mirrors the backend's project, so its line,
/// graph and settings follow every change from any window or agent, and it
/// sends each edit as an op.
#[component]
#[must_use]
pub fn LineEditorChild(init: LineEditorInit) -> impl IntoView {
    let initial_tab = init.initial_tab.unwrap_or_else(|| "general".to_string());
    let line_id = init.line_id;
    let window_label = crate::tauri_bridge::get_current_window_label().unwrap_or_default();
    let project = crate::state_sync::mirror(&window_label);
    let edited_line: Signal<Option<Line>> = create_memo(move |_| {
        project
            .lines
            .with(|lines| lines.iter().find(|line| line.id == line_id).cloned())
    })
    .into();
    let target = EditTarget {
        line: ObjectId::Line(line_id),
        generations: project.generations,
    };
    let active_tab = create_rw_signal(initial_tab);

    // Persistent UI state for StopsTab
    let time_mode = create_rw_signal(TimeDisplayMode::Difference);
    let route_direction = create_rw_signal(RouteDirection::Forward);
    let first_station = create_rw_signal(None::<String>);

    let tabs = store_value(vec![
        Tab {
            id: "general".to_string(),
            label: "General".to_string(),
        },
        Tab {
            id: "stops".to_string(),
            label: "Stops".to_string(),
        },
        Tab {
            id: "schedule".to_string(),
            label: "Schedule".to_string(),
        },
    ]);

    view! {
        <div class="child-window-content">
            <Show when=move || edited_line.get().is_some()>
                <TabView tabs=tabs.get_value() active_tab=active_tab>
                    <GeneralTab
                        edited_line=edited_line
                        target=target
                        active_tab=active_tab
                    />
                    <StopsTab
                        edited_line=edited_line
                        graph=project.graph
                        active_tab=active_tab
                        target=target
                        time_mode=time_mode
                        route_direction=route_direction
                        first_station=first_station
                    />
                    <ScheduleTab
                        edited_line=edited_line
                        graph=project.graph
                        target=target
                        active_tab=active_tab
                    />
                </TabView>
            </Show>
        </div>
    }
}

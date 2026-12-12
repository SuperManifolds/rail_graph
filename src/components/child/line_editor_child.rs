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
use railgraph_core::ui_actions::LineEditorTab;

/// Shown in place of the editor once its line is gone. Undoing the deletion
/// brings the editor back.
#[component]
fn DeletedLineNotice() -> impl IntoView {
    view! {
        <p class="help-text">
            "This line was deleted, or its project was closed. Undo the deletion to edit it again, or close this window."
        </p>
    }
}

/// The line editor window. It mirrors the backend's project, so its line,
/// graph and settings follow every change from any window or agent, and it
/// sends each edit as an op.
#[component]
#[must_use]
pub fn LineEditorChild(init: LineEditorInit) -> impl IntoView {
    let initial_tab = init
        .initial_tab
        .unwrap_or_else(|| LineEditorTab::General.id().to_string());
    let line_id = init.line_id;
    let project = crate::state_sync::mirror();
    let edited_line: Signal<Option<Line>> = create_memo(move |_| {
        project
            .lines
            .with(|lines| lines.iter().find(|line| line.id == line_id).cloned())
    })
    .into();
    // Whether the line has been shown, so a missing line reads as deleted
    // and not as still loading.
    let line_seen = create_memo(move |seen: Option<&bool>| {
        seen.copied().unwrap_or(false) || edited_line.with(Option::is_some)
    });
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
            id: LineEditorTab::General.id().to_string(),
            label: "General".to_string(),
        },
        Tab {
            id: LineEditorTab::Stops.id().to_string(),
            label: "Stops".to_string(),
        },
        Tab {
            id: LineEditorTab::Schedule.id().to_string(),
            label: "Schedule".to_string(),
        },
    ]);

    view! {
        <div class="child-window-content">
            <Show
                when=move || edited_line.with(Option::is_some)
                fallback=move || line_seen.get().then(DeletedLineNotice)
            >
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

use super::{auto_schedule_form::AutoScheduleForm, EditTarget, ManualDeparturesList};
use crate::components::tab_view::TabPanel;
use crate::models::{Line, RailwayGraph, ScheduleMode};
use leptos::{
    component, event_target_checked, view, IntoView, ReadSignal, RwSignal, Show, Signal, SignalGet,
};
use railgraph_core::ops::ScheduleOp;
use railgraph_core::ui_actions::LineEditorTab;

#[component]
pub fn ScheduleTab(
    edited_line: Signal<Option<Line>>,
    graph: ReadSignal<RailwayGraph>,
    target: EditTarget,
    active_tab: RwSignal<String>,
) -> impl IntoView {
    view! {
        <TabPanel when=Signal::derive(move || active_tab.get() == LineEditorTab::Schedule.id())>
            <div class="line-editor-content">
                <div class="form-group">
                    <label>
                        <input
                            type="checkbox"
                            checked=move || matches!(edited_line.get().map(|l| l.schedule_mode).unwrap_or_default(), ScheduleMode::Auto)
                            on:change=move |ev| {
                                let mode = if event_target_checked(&ev) { ScheduleMode::Auto } else { ScheduleMode::Manual };
                                target.schedule_op(
                                    "Set schedule mode",
                                    ScheduleOp::SetScheduleMode { line: target.line, mode },
                                );
                            }
                        />
                        " Auto Schedule"
                    </label>
                </div>

                <Show when=move || matches!(edited_line.get().map(|l| l.schedule_mode).unwrap_or_default(), ScheduleMode::Auto)>
                    <AutoScheduleForm edited_line=edited_line target=target />
                </Show>

                <div class="manual-departures-section">
                    <ManualDeparturesList
                        edited_line=edited_line
                        graph=graph
                        target=target
                    />
                </div>
            </div>
        </TabPanel>
    }
}

mod auto_schedule_form;
mod empty_route_setup;
mod general_tab;
mod manual_departure_editor;
mod manual_departures_list;
mod platform_column;
mod platform_select;
mod schedule_tab;
mod station_select;
mod stop_row;
mod stops_tab;
mod time_column;
mod track_column;
mod wait_time_column;

pub use crate::models::StationPosition;
pub use general_tab::GeneralTab;
pub use manual_departure_editor::ManualDepartureEditor;
pub use manual_departures_list::ManualDeparturesList;
pub use platform_column::PlatformColumn;
pub use platform_select::PlatformSelect;
pub use schedule_tab::ScheduleTab;
pub use station_select::StationSelect;
pub use stop_row::StopRow;
pub use stops_tab::StopsTab;
pub use time_column::{TimeColumn, TimeDisplayMode};
pub use track_column::TrackColumn;
pub use wait_time_column::WaitTimeColumn;

use crate::components::native_window::NativeWindow;
use crate::models::Line;
use crate::window_protocol::LineEditorInit;
use leptos::{
    component, store_value, view, IntoView, ReadSignal, Signal, SignalWith, SignalWithUntracked,
};
use petgraph::stable_graph::NodeIndex;
use railgraph_core::ops::{IdGenerations, LineField, LineOp, ObjectId, Op, ScheduleOp};

/// The line a line editor edits, and what it needs to name graph objects in
/// the ops it sends.
#[derive(Clone, Copy)]
pub struct EditTarget {
    pub line: ObjectId,
    pub generations: ReadSignal<IdGenerations>,
}

impl EditTarget {
    /// Send a line op as one undoable step labelled `label`.
    pub fn line_op(self, label: &str, op: LineOp) {
        crate::state_sync::dispatch(vec![Op::Line(op)], label);
    }

    /// Send a schedule op as one undoable step labelled `label`.
    pub fn schedule_op(self, label: &str, op: ScheduleOp) {
        crate::state_sync::dispatch(vec![Op::Schedule(op)], label);
    }

    /// Set one field of the line.
    pub fn set_field(self, label: &str, field: LineField) {
        self.line_op(
            label,
            LineOp::SetLineField {
                line: self.line,
                field,
            },
        );
    }

    /// The id of a graph node under the generations of the last applied change.
    #[must_use]
    pub fn node_id(self, index: NodeIndex) -> ObjectId {
        self.generations
            .with_untracked(|generations| generations.node_id(index))
    }
}

#[component]
pub fn LineEditor(
    line_id: uuid::Uuid,
    lines: ReadSignal<Vec<Line>>,
    is_open: Signal<bool>,
    set_is_open: impl Fn(bool) + 'static,
    #[prop(default = None)] initial_tab: Option<String>,
) -> impl IntoView {
    let set_is_open = store_value(set_is_open);
    let initial_tab = store_value(initial_tab);

    let window_title = Signal::derive(move || {
        lines.with(|lines| {
            lines.iter().find(|line| line.id == line_id).map_or_else(
                || "Edit Line".to_string(),
                |line| format!("Edit Line: {}", line.name),
            )
        })
    });

    view! {
        <NativeWindow
            is_open=is_open
            title=window_title
            on_close=move || set_is_open.with_value(|f| f(false))
            window_type="line-editor"
            init_data=Signal::derive(move || {
                serde_json::to_string(&LineEditorInit {
                    initial_tab: initial_tab.get_value(),
                    line_id,
                }).unwrap_or_default()
            })
            size=(900, 700)
            position_key="line-editor"
        />
    }
}

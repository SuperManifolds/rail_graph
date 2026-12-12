use leptos::{component, view, IntoView, ReadSignal, WriteSignal, create_signal, create_effect, SignalGet, SignalGetUntracked, SignalSet, Callable, Fragment};
use crate::components::line_controls::LineControls;
use crate::components::button::Button;
use crate::components::importer::Importer;
use crate::components::settings::Settings;
use crate::models::{Line, LineFolder, ProjectSettings};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::MouseEvent;
use railgraph_core::ops::{LineOp, ObjectId, Op};
use railgraph_core::ui_actions::{LineEditorTab, UiAction};
use crate::components::agent_presence::AgentPresence;

type ViewFn = Box<dyn Fn() -> Fragment>;

/// Bounds of the sidebar width when resized, in pixels.
pub const MIN_SIDEBAR_WIDTH: f64 = 200.0;
pub const MAX_SIDEBAR_WIDTH: f64 = 600.0;

/// Tab a new line's editor opens on.
const NEW_LINE_EDITOR_TAB: LineEditorTab = LineEditorTab::General;

/// Create a line named "Line N" with the lowest free N, then open its editor.
fn create_line(set_editor_request: WriteSignal<Option<(uuid::Uuid, String)>>) {
    leptos::spawn_local(async move {
        let ops = [Op::Line(LineOp::CreateLine { name: None })];
        match crate::tauri_bridge::apply_ops(&ops, "Create line").await {
            Ok(result) => {
                if let Some(ObjectId::Line(id)) = result.created.first() {
                    set_editor_request.set(Some((*id, NEW_LINE_EDITOR_TAB.id().to_string())));
                }
            }
            Err(e) => leptos::logging::error!("Create line failed: {e}"),
        }
    });
}

#[component]
#[must_use]
#[allow(clippy::too_many_lines)]
pub fn Sidebar(
    lines: ReadSignal<Vec<Line>>,
    folders: ReadSignal<Vec<LineFolder>>,
    settings: ReadSignal<ProjectSettings>,
    on_create_view: leptos::Callback<railgraph_core::ops::ViewOp>,
    on_line_editor_opened: leptos::Callback<uuid::Uuid>,
    on_line_editor_closed: leptos::Callback<uuid::Uuid>,
    sidebar_width: ReadSignal<f64>,
    set_sidebar_width: WriteSignal<f64>,
    #[prop(default = None)]
    on_width_change: Option<leptos::Callback<f64>>,
    #[prop(default = None)]
    on_open_changelog: Option<leptos::Callback<()>>,
    #[prop(default = None)]
    header_children: Option<ViewFn>,
    #[prop(default = None)]
    footer_children: Option<ViewFn>,
) -> impl IntoView {
    // Resize state
    let (is_resizing_sidebar, set_is_resizing_sidebar) = create_signal(false);
    let (resize_start_x, set_resize_start_x) = create_signal(0.0);

    // Requests to open a line editor: from view actions, or for a line just created here
    let (editor_request, set_editor_request) = create_signal(None::<(uuid::Uuid, String)>);
    crate::ui_dispatch::subscribe(move |action| {
        if let UiAction::OpenLineEditor { line: ObjectId::Line(line), tab } = action {
            set_editor_request.set(Some((*line, tab.id().to_string())));
        }
    });
    let (resize_start_width, set_resize_start_width) = create_signal(0.0);
    let (is_hovering_resize_edge, set_is_hovering_resize_edge) = create_signal(false);

    // Mouse event handlers for sidebar resize
    let handle_sidebar_mousedown = move |ev: leptos::ev::MouseEvent| {
        let x = f64::from(ev.offset_x());
        let resize_handle_width = 3.0;

        // Check if mouse is near the left edge
        if x < resize_handle_width {
            set_is_resizing_sidebar.set(true);
            set_resize_start_x.set(f64::from(ev.client_x()));
            set_resize_start_width.set(sidebar_width.get());
            ev.prevent_default();
        }
    };

    let handle_sidebar_mousemove = move |ev: leptos::ev::MouseEvent| {
        // Check for hover (only when not resizing)
        if !is_resizing_sidebar.get() {
            let x = f64::from(ev.offset_x());
            let resize_handle_width = 3.0;
            set_is_hovering_resize_edge.set(x < resize_handle_width);
        }
    };

    let handle_sidebar_mouseleave = move |_ev: leptos::ev::MouseEvent| {
        set_is_hovering_resize_edge.set(false);
    };

    // Attach window-level event listeners when resizing starts
    create_effect(move |_| {
        if is_resizing_sidebar.get() {
            let window = leptos::window();

            // Handle mouse move
            let mousemove_closure = Closure::wrap(Box::new(move |ev: MouseEvent| {
                let client_x = f64::from(ev.client_x());
                let delta_x = resize_start_x.get_untracked() - client_x;
                let new_width = (resize_start_width.get_untracked() + delta_x).clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
                set_sidebar_width.set(new_width);
            }) as Box<dyn FnMut(_)>);

            let _ = window.add_event_listener_with_callback(
                "mousemove",
                mousemove_closure.as_ref().unchecked_ref()
            );

            // Handle mouse up
            let mouseup_closure = Closure::wrap(Box::new(move |_ev: MouseEvent| {
                // Save sidebar width when resize completes
                if let Some(callback) = on_width_change {
                    callback.call(sidebar_width.get_untracked());
                }
                set_is_resizing_sidebar.set(false);
            }) as Box<dyn FnMut(_)>);

            let _ = window.add_event_listener_with_callback(
                "mouseup",
                mouseup_closure.as_ref().unchecked_ref()
            );

            // Return cleanup function to remove listeners when effect re-runs or component unmounts
            leptos::on_cleanup(move || {
                let window = leptos::window();
                let _ = window.remove_event_listener_with_callback(
                    "mousemove",
                    mousemove_closure.as_ref().unchecked_ref()
                );
                let _ = window.remove_event_listener_with_callback(
                    "mouseup",
                    mouseup_closure.as_ref().unchecked_ref()
                );
            });
        }
    });

    // Cursor style based on resize state
    let sidebar_cursor_style = move || {
        if is_resizing_sidebar.get() || is_hovering_resize_edge.get() {
            "cursor: col-resize;"
        } else {
            ""
        }
    };

    view! {
        <div
            class="sidebar"
            style=move || format!("width: {}px; {}", sidebar_width.get(), sidebar_cursor_style())
            on:mousedown=handle_sidebar_mousedown
            on:mousemove=handle_sidebar_mousemove
            on:mouseleave=handle_sidebar_mouseleave
        >
            <div class="sidebar-header">
                {header_children.as_ref().map(|f| f())}
            </div>
            <LineControls
                lines=lines
                folders=folders
                on_create_view=on_create_view
                settings=settings
                on_line_editor_opened=on_line_editor_opened
                on_line_editor_closed=on_line_editor_closed
                open_editor_request=Some(editor_request)
            />
            <div class="sidebar-footer">
                <Button
                    class="import-button"
                    on_click=leptos::Callback::new(move |_| crate::ui_dispatch::run(UiAction::OpenProjectManager))
                    shortcut_id="manage_projects"
                    title="Manage Projects"
                >
                    <i class="fa-solid fa-folder"></i>
                </Button>
                <Button
                    class="import-button"
                    on_click=leptos::Callback::new(move |_| create_line(set_editor_request))
                    shortcut_id="create_line"
                    title="Create new line"
                >
                    <i class="fa-solid fa-plus"></i>
                </Button>
                <Importer settings=settings />
                {footer_children.as_ref().map(|f| f())}
                <Settings
                    on_open_changelog=move || {
                        if let Some(callback) = on_open_changelog {
                            callback.call(());
                        }
                    }
                />
            </div>
            <AgentPresence />
        </div>
    }
}

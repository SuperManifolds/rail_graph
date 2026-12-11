use crate::state_sync::LegacyWrite;
use leptos::{component, view, IntoView, ReadSignal, WriteSignal, create_signal, create_effect, SignalGet, SignalGetUntracked, SignalSet, Callable, Fragment};
use crate::components::line_controls::LineControls;
use crate::components::button::Button;
use crate::components::importer::Importer;
use crate::components::settings::Settings;
use crate::models::{RailwayGraph, Line, LineFolder, ProjectSettings, GraphView};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::JsCast;
use web_sys::MouseEvent;
use railgraph_core::ops::{LineOp, ObjectId, Op};

type ViewFn = Box<dyn Fn() -> Fragment>;

/// Tab a new line's editor opens on.
const NEW_LINE_EDITOR_TAB: &str = "general";

/// Create a line named "Line N" with the lowest free N, then open its editor.
fn create_line(set_editor_request: WriteSignal<Option<(uuid::Uuid, String)>>) {
    leptos::spawn_local(async move {
        let ops = [Op::Line(LineOp::CreateLine { name: None })];
        match crate::tauri_bridge::apply_ops(&ops, "Create line").await {
            Ok(result) => {
                if let Some(ObjectId::Line(id)) = result.created.first() {
                    set_editor_request.set(Some((*id, NEW_LINE_EDITOR_TAB.to_string())));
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
    set_lines: LegacyWrite<Vec<Line>>,
    folders: ReadSignal<Vec<LineFolder>>,
    set_folders: LegacyWrite<Vec<LineFolder>>,
    graph: ReadSignal<RailwayGraph>,
    set_graph: LegacyWrite<RailwayGraph>,
    settings: ReadSignal<ProjectSettings>,
    set_settings: LegacyWrite<ProjectSettings>,
    on_create_view: leptos::Callback<GraphView>,
    on_line_editor_opened: leptos::Callback<uuid::Uuid>,
    on_line_editor_closed: leptos::Callback<uuid::Uuid>,
    sidebar_width: ReadSignal<f64>,
    set_sidebar_width: WriteSignal<f64>,
    #[prop(default = None)]
    on_width_change: Option<leptos::Callback<f64>>,
    #[prop(default = None)]
    on_open_changelog: Option<leptos::Callback<()>>,
    #[prop(default = None)]
    on_open_project_manager: Option<leptos::Callback<()>>,
    #[prop(default = None)]
    header_children: Option<ViewFn>,
    #[prop(default = None)]
    footer_children: Option<ViewFn>,
    #[prop(default = None)]
    open_editor_request: Option<ReadSignal<Option<(uuid::Uuid, String)>>>,
) -> impl IntoView {
    // Resize state
    let (is_resizing_sidebar, set_is_resizing_sidebar) = create_signal(false);
    let (resize_start_x, set_resize_start_x) = create_signal(0.0);

    // Requests to open a line editor: from the caller, or for a line just created here
    let (editor_request, set_editor_request) = create_signal(None::<(uuid::Uuid, String)>);
    if let Some(external_request) = open_editor_request {
        create_effect(move |_| {
            if let Some(request) = external_request.get() {
                set_editor_request.set(Some(request));
            }
        });
    }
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
                let new_width = (resize_start_width.get_untracked() + delta_x).clamp(200.0, 600.0);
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
                set_lines=set_lines
                folders=folders
                set_folders=set_folders
                graph=graph
                on_create_view=on_create_view
                settings=settings
                set_settings=set_settings
                on_line_editor_opened=on_line_editor_opened
                on_line_editor_closed=on_line_editor_closed
                open_editor_request=Some(editor_request)
            />
            <div class="sidebar-footer">
                <Button
                    class="import-button"
                    on_click=leptos::Callback::new(move |_| {
                        if let Some(callback) = on_open_project_manager {
                            callback.call(());
                        }
                    })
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
                <Importer lines=lines set_lines=set_lines graph=graph set_graph=set_graph settings=settings />
                {footer_children.as_ref().map(|f| f())}
                <Settings
                    settings=leptos::Signal::derive(move || settings.get())
                    set_settings=move |s| set_settings.legacy_set_settings(s)
                    on_open_changelog=move || {
                        if let Some(callback) = on_open_changelog {
                            callback.call(());
                        }
                    }
                />
            </div>
        </div>
    }
}
